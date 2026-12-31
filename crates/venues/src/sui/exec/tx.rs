//! A programmable transaction with its sender, gas, and expiration.

use sui_sdk_types::{
    Address, Digest, GasPayment, ObjectReference, ProgrammableTransaction, Transaction,
    TransactionExpiration, TransactionKind,
};

/// The validity window an address-balance transaction must carry.
///
/// With no gas coin to mutate, nothing in the transaction itself stops a
/// replay, so the node requires a bounded `ValidDuring` expiration and
/// remembers executed digests for that window. Sui accepts a window of one
/// epoch, or of two where multi-epoch expiration is enabled
/// (`TransactionData::validity_check` in `sui-types/src/transaction.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidDuring {
    /// The epoch the transaction is built in.
    pub epoch: u64,
    /// Whether it may also execute in the next epoch. Off by default: a
    /// one-epoch window is accepted under either protocol setting, and a
    /// transaction caught by an epoch change then fails as expired, which
    /// is a definite answer.
    pub through_next_epoch: bool,
    /// The chain's identifier, the digest of its genesis checkpoint.
    pub chain: Digest,
    /// Tells apart two transactions that are otherwise the same bytes. Two
    /// transactions with one digest are one transaction to the network.
    pub nonce: u32,
}

impl ValidDuring {
    pub fn expiration(&self) -> TransactionExpiration {
        TransactionExpiration::ValidDuring {
            min_epoch: Some(self.epoch),
            max_epoch: Some(self.epoch + u64::from(self.through_next_epoch)),
            min_timestamp: None,
            max_timestamp: None,
            chain: self.chain,
            nonce: self.nonce,
        }
    }
}

/// What pays for gas.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GasPaymentSource {
    /// Gas coins the gas owner holds. A coin is an owned object: a second
    /// transaction naming the same coin version locks it, so reserve coins
    /// through a [`crate::sui::exec::GasCoinPool`].
    Coins {
        objects: Vec<ObjectReference>,
        /// The epoch the transaction is built in, and the last it may
        /// execute in. Without it a transaction whose submit had no answer
        /// could never be known not to have executed.
        epoch: u64,
    },
    /// The gas owner's SUI address balance: no gas object at all.
    AddressBalance(ValidDuring),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GasSettings {
    /// The price per gas unit, at or above the epoch's reference gas price.
    pub price: u64,
    /// The most the transaction may spend, in MIST.
    pub budget: u64,
    pub payment: GasPaymentSource,
    /// Who pays, where it is not the sender.
    pub sponsor: Option<Address>,
}

/// The transaction a sender signs.
pub fn assemble(
    sender: Address,
    programmable: ProgrammableTransaction,
    gas: &GasSettings,
) -> Transaction {
    let (objects, expiration) = match &gas.payment {
        GasPaymentSource::Coins { objects, epoch } => {
            (objects.clone(), TransactionExpiration::Epoch(*epoch))
        }
        GasPaymentSource::AddressBalance(valid_during) => (Vec::new(), valid_during.expiration()),
    };
    Transaction {
        kind: TransactionKind::ProgrammableTransaction(programmable),
        sender,
        gas_payment: GasPayment {
            objects,
            owner: gas.sponsor.unwrap_or(sender),
            price: gas.price,
            budget: gas.budget,
        },
        expiration,
    }
}

/// Assemble a transaction paid from the sender's SUI address balance with a
/// two-epoch `ValidDuring` expiration window.
pub fn assemble_address_balance(
    sender: Address,
    programmable: ProgrammableTransaction,
    price: u64,
    budget: u64,
    epoch: u64,
    chain: Digest,
    nonce: u32,
) -> Transaction {
    assemble(
        sender,
        programmable,
        &GasSettings {
            price,
            budget,
            payment: GasPaymentSource::AddressBalance(ValidDuring {
                epoch,
                through_next_epoch: true,
                chain,
                nonce,
            }),
            sponsor: None,
        },
    )
}

/// The transaction's BCS bytes: what its digest and signature cover.
pub fn transaction_bytes(transaction: &Transaction) -> Vec<u8> {
    bcs::to_bytes(transaction).expect("a transaction always serializes")
}

/// The last epoch the transaction can execute in, if it names one.
pub fn last_valid_epoch(transaction: &Transaction) -> Option<u64> {
    match &transaction.expiration {
        TransactionExpiration::Epoch(epoch) => Some(*epoch),
        TransactionExpiration::ValidDuring { max_epoch, .. }
        | TransactionExpiration::Validity { max_epoch, .. } => *max_epoch,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sui::exec::ptb::Ptb;

    fn valid_during(through_next_epoch: bool) -> ValidDuring {
        ValidDuring {
            epoch: 1337,
            through_next_epoch,
            chain: Digest::new([9; 32]),
            nonce: 5,
        }
    }

    #[test]
    fn address_balance_gas_names_no_coin_and_one_epoch() {
        let gas = GasSettings {
            price: 100,
            budget: 25_000_000,
            payment: GasPaymentSource::AddressBalance(valid_during(false)),
            sponsor: None,
        };
        let sender = Address::new([3; 32]);
        let transaction = assemble(sender, Ptb::new().finish(), &gas);
        assert!(transaction.gas_payment.objects.is_empty());
        assert_eq!(transaction.gas_payment.owner, sender);
        assert_eq!(
            transaction.expiration,
            TransactionExpiration::ValidDuring {
                min_epoch: Some(1337),
                max_epoch: Some(1337),
                min_timestamp: None,
                max_timestamp: None,
                chain: Digest::new([9; 32]),
                nonce: 5,
            }
        );
        assert_eq!(last_valid_epoch(&transaction), Some(1337));
    }

    #[test]
    fn a_two_epoch_window_ends_one_epoch_later() {
        let TransactionExpiration::ValidDuring {
            min_epoch,
            max_epoch,
            ..
        } = valid_during(true).expiration()
        else {
            panic!("not a ValidDuring expiration");
        };
        assert_eq!((min_epoch, max_epoch), (Some(1337), Some(1338)));
    }

    #[test]
    fn coin_gas_names_the_coins_and_expires_after_its_epoch() {
        let coin = ObjectReference::new(Address::new([7; 32]), 12, Digest::new([8; 32]));
        let sponsor = Address::new([4; 32]);
        let gas = GasSettings {
            price: 150,
            budget: 1_000,
            payment: GasPaymentSource::Coins {
                objects: vec![coin.clone()],
                epoch: 1337,
            },
            sponsor: Some(sponsor),
        };
        let transaction = assemble(Address::new([3; 32]), Ptb::new().finish(), &gas);
        assert_eq!(transaction.gas_payment.objects, vec![coin]);
        assert_eq!(transaction.gas_payment.owner, sponsor);
        assert_eq!(transaction.gas_payment.price, 150);
        // So an unanswered submit becomes final once the epoch is over.
        assert_eq!(transaction.expiration, TransactionExpiration::Epoch(1337));
        assert_eq!(last_valid_epoch(&transaction), Some(1337));
    }

    #[test]
    fn nonces_give_otherwise_equal_transactions_different_digests() {
        let build = |nonce| {
            let gas = GasSettings {
                price: 100,
                budget: 1_000,
                payment: GasPaymentSource::AddressBalance(ValidDuring {
                    nonce,
                    ..valid_during(false)
                }),
                sponsor: None,
            };
            assemble(Address::new([3; 32]), Ptb::new().finish(), &gas).digest()
        };
        assert_eq!(build(1), build(1));
        assert_ne!(build(1), build(2));
    }
}
