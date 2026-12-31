//! Transaction simulation, and submission behind an explicit enable.
//!
//! [`Executor::simulate`] asks the node to run a transaction without
//! executing it. [`Executor::submit`] broadcasts one, and refuses to unless
//! the executor was built with [`SubmitPolicy::Enabled`]; the default is
//! [`SubmitPolicy::Disabled`], and a disabled executor never reaches the
//! transport's `execute`.
//!
//! A submit that gets no answer is not a failure. The transaction may still
//! execute, so the error carries its digest and the caller must
//! [`Executor::reconcile`] it before sending anything that assumes it did
//! not: a retry of the same intent would otherwise place a second order.
//!
//! The only way to reach a node's `ExecuteTransaction` through this crate is
//! [`Transport::execute`], which takes a [`SubmitPermit`]; only
//! [`Executor::submit`] can make one, and only after the policy, the gas
//! limits, and every signature have been checked.

use crate::sui::exec::gas::{GasError, GasLimits};
use crate::sui::exec::outcome::{Execution, ExecutionFailure, Malformed};
use crate::sui::exec::transport::Transport;
use crate::sui::exec::tx::last_valid_epoch;
use std::fmt;
use std::time::Duration;
use sui_crypto::{SuiVerifier, UserSignatureVerifier};
use sui_sdk_types::{Address, SimpleSignature, Transaction, UserSignature};
use tonic::{Code, Status};

/// Proof that [`Executor::submit`] cleared a transaction to be broadcast.
///
/// [`Transport::execute`] takes one, and nothing outside this module can
/// build one. The type itself is public:
///
/// ```
/// let _ = std::mem::size_of::<monte_venues::sui::exec::SubmitPermit>();
/// ```
///
/// but neither of these compiles:
///
/// ```compile_fail
/// let permit = monte_venues::sui::exec::SubmitPermit { _cleared: () };
/// ```
///
/// ```compile_fail
/// let permit = monte_venues::sui::exec::SubmitPermit::new();
/// ```
#[derive(Debug)]
pub struct SubmitPermit {
    _cleared: (),
}

impl SubmitPermit {
    /// Private to this module and its tests: only `submit` clears a send.
    fn new() -> Self {
        Self { _cleared: () }
    }
}

/// Whether an executor may broadcast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubmitPolicy {
    /// Build, sign, and simulate only. [`Executor::submit`] returns
    /// [`SubmitError::Disabled`] without touching the network.
    #[default]
    Disabled,
    /// [`Executor::submit`] broadcasts. Set only by a deployment that means
    /// to trade.
    Enabled,
}

#[derive(Debug)]
pub enum SimulateError {
    /// The node refused the transaction before running it (an object the
    /// sender cannot use, gas that does not cover the budget, a malformed
    /// argument), or could not be reached.
    Rpc(Status),
    /// The transaction ran and failed. `failure` says where; `execution`
    /// has the gas it would have been charged.
    Failed {
        failure: ExecutionFailure,
        execution: Box<Execution>,
    },
    Malformed(Malformed),
}

impl fmt::Display for SimulateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rpc(status) => write!(f, "transaction simulation was refused: {status}"),
            Self::Failed { failure, .. } => write!(f, "transaction simulation failed: {failure}"),
            Self::Malformed(malformed) => malformed.fmt(f),
        }
    }
}

impl std::error::Error for SimulateError {}

#[derive(Debug)]
pub enum SubmitError {
    /// The executor is not enabled to broadcast. Nothing was sent.
    Disabled,
    /// A transaction needs at least its sender's signature. Nothing was sent.
    Unsigned,
    /// A signature does not verify against these transaction bytes, or none
    /// is the sender's: it was made for other bytes or by another key.
    /// Nothing was sent.
    BadSignature(String),
    /// The gas budget or price is outside the executor's [`GasLimits`].
    /// Nothing was sent.
    GasLimit(GasError),
    /// The node refused the transaction without executing it.
    Rejected(Status),
    /// No definite answer: the transaction may have executed, or may yet.
    /// Reconcile `digest` before retrying.
    Ambiguous { digest: String, cause: String },
    /// The transaction executed and failed. Gas was charged, and nothing
    /// else it did took effect.
    Failed {
        failure: ExecutionFailure,
        execution: Box<Execution>,
    },
}

impl fmt::Display for SubmitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => f.write_str("submitting transactions is not enabled"),
            Self::Unsigned => f.write_str("the transaction has no signature"),
            Self::BadSignature(why) => write!(f, "refusing a bad signature: {why}"),
            Self::GasLimit(error) => write!(f, "refusing the transaction's gas: {error}"),
            Self::Rejected(status) => write!(f, "the node refused the transaction: {status}"),
            Self::Ambiguous { digest, cause } => write!(
                f,
                "no definite answer for transaction {digest} ({cause}); it may still execute"
            ),
            Self::Failed { failure, .. } => write!(f, "the transaction failed: {failure}"),
        }
    }
}

impl std::error::Error for SubmitError {}

/// What became of a transaction whose submit had no definite answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reconciled {
    /// It is in a checkpoint; its effects say whether it succeeded.
    Executed(Box<Execution>),
    /// Not in a checkpoint yet, and it can still execute. Ask again.
    Pending,
    /// Not in a checkpoint, and the last epoch it could execute in is over:
    /// it never will.
    Expired,
}

/// Whether a refused submit is known not to have executed. Only refusals
/// the node makes before it hands a transaction to validators count;
/// anything else, including a connection that failed at an unknown point,
/// is ambiguous.
///
/// From the full node's error mapping (`MystenLabs/sui` at `835949e7`,
/// `crates/sui-rpc-api/src/error.rs`, `From<TransactionSubmissionError>`,
/// with `crates/sui-core/src/transaction_driver/error.rs` and
/// `transaction_orchestrator.rs`):
///
/// - `ResourceExhausted` is only `TransactionFailed` with category
///   `ValidatorOverloaded`, which the transaction driver reports after it
///   submitted to validators, including when it gives up with an `Aborted`
///   error that may already have observed effects. Ambiguous.
/// - `InvalidArgument` is a bad user signature, a request that does not
///   decode, early validation, or more than a third of the stake rejecting
///   the transaction as invalid: none of these can execute. But a driver
///   `Aborted` error whose only errors are non-retriable ones is also
///   categorized as an invalid transaction; its text says it was aborted
///   and is "retriable with another submission". That one is ambiguous.
/// - `Unavailable` (timeouts, overload, and an HTTP 429 from a proxy, which
///   gRPC also maps here), `FailedPrecondition`, `Aborted`, `Internal`, and
///   everything else: ambiguous.
fn definitely_not_executed(status: &Status) -> bool {
    match status.code() {
        Code::InvalidArgument => {
            let message = status.message().to_ascii_lowercase();
            !(message.contains("aborted")
                || message.contains("retriable with another submission")
                || message.contains("observed effects"))
        }
        Code::Unauthenticated | Code::PermissionDenied | Code::Unimplemented => true,
        _ => false,
    }
}

/// Verify a single user signature against `transaction` and return the address
/// derived from the signing key or multisig committee.
fn verify_user_signature(
    transaction: &Transaction,
    signature: &UserSignature,
) -> Result<Address, SubmitError> {
    let signer_address = match signature {
        UserSignature::Simple(SimpleSignature::Ed25519 { public_key, .. }) => {
            public_key.derive_address()
        }
        UserSignature::Simple(SimpleSignature::MlDsa65 { public_key, .. }) => {
            public_key.derive_address()
        }
        UserSignature::Multisig(multisig) => multisig.derive_address(),
        _ => {
            return Err(SubmitError::BadSignature(format!(
                "cannot verify a {:?} signature here",
                signature.scheme()
            )));
        }
    };
    UserSignatureVerifier::new()
        .verify_transaction(transaction, signature)
        .map_err(|err| {
            SubmitError::BadSignature(format!(
                "a signature by {signer_address} does not verify against this transaction: {err}"
            ))
        })?;
    Ok(signer_address)
}

/// Every signature verifies over exactly `transaction`'s signing digest,
/// and one of them is the sender's (or an explicitly configured Address Alias
/// key for the sender).
fn check_signatures(
    transaction: &Transaction,
    signatures: &[UserSignature],
    sender_aliases: &[(Address, Address)],
) -> Result<(), SubmitError> {
    if signatures.is_empty() {
        return Err(SubmitError::Unsigned);
    }
    let mut signers: Vec<Address> = Vec::with_capacity(signatures.len());
    for signature in signatures {
        signers.push(verify_user_signature(transaction, signature)?);
    }
    let sender_signed = signers.contains(&transaction.sender)
        || sender_aliases
            .iter()
            .any(|(sender, alias)| *sender == transaction.sender && signers.contains(alias));
    if !sender_signed {
        return Err(SubmitError::BadSignature(format!(
            "no signature is the sender's ({})",
            transaction.sender
        )));
    }
    Ok(())
}

pub struct Executor<T> {
    transport: T,
    submit: SubmitPolicy,
    submit_timeout: Duration,
    gas_limits: GasLimits,
    sender_aliases: Vec<(Address, Address)>,
}

impl<T: Transport> Executor<T> {
    /// An executor that simulates and never broadcasts.
    pub fn new(transport: T) -> Self {
        Self {
            transport,
            submit: SubmitPolicy::default(),
            submit_timeout: Duration::from_secs(10),
            gas_limits: GasLimits::default(),
            sender_aliases: Vec::new(),
        }
    }

    /// Allow `alias_key_address` (`P`) to satisfy the local sender-signature
    /// check for `sender` (`A`) when Sui's on-chain `AddressAliases` authorizes
    /// `P` to sign for `A` (e.g., post-quantum ML-DSA-65 rotation).
    pub fn with_sender_alias(mut self, sender: Address, alias_key_address: Address) -> Self {
        self.sender_aliases.push((sender, alias_key_address));
        self
    }

    /// The most gas a submitted transaction may name. The defaults are in
    /// [`GasLimits::default`].
    pub fn with_gas_limits(mut self, limits: GasLimits) -> Self {
        self.gas_limits = limits;
        self
    }

    pub fn gas_limits(&self) -> GasLimits {
        self.gas_limits
    }

    /// Update the gas limits (for example, raising `max_price` when Sui's
    /// epoch reference gas price increases).
    pub fn set_gas_limits(&mut self, limits: GasLimits) {
        self.gas_limits = limits;
    }

    /// Allow or forbid broadcasting. The caller passes
    /// [`SubmitPolicy::Enabled`] explicitly; nothing else sets it.
    pub fn with_submit_policy(mut self, policy: SubmitPolicy) -> Self {
        self.submit = policy;
        self
    }

    /// How long a submit waits for the node before it is ambiguous.
    pub fn with_submit_timeout(mut self, timeout: Duration) -> Self {
        self.submit_timeout = timeout;
        self
    }

    pub fn submit_policy(&self) -> SubmitPolicy {
        self.submit
    }

    /// The transport, read-only: broadcasting goes through
    /// [`Executor::submit`] alone.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Read the current Sui epoch and reference gas price from the transport.
    pub async fn epoch(&mut self) -> Result<crate::sui::exec::EpochInfo, Status> {
        self.transport.epoch().await
    }

    /// Read `owner`'s current SUI address balance (in MIST) from the transport.
    pub async fn sui_address_balance(&mut self, owner: Address) -> Result<u64, Status> {
        self.transport.sui_address_balance(owner).await
    }

    #[cfg(test)]
    pub(crate) fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Run `transaction` through the node's transaction simulation. Executes
    /// nothing and needs no signature.
    pub async fn simulate(
        &mut self,
        transaction: &Transaction,
    ) -> Result<Execution, SimulateError> {
        let response = self
            .transport
            .simulate(transaction)
            .await
            .map_err(SimulateError::Rpc)?;
        let executed = response
            .transaction
            .as_ref()
            .ok_or(SimulateError::Malformed(Malformed("transaction")))?;
        let mut execution = Execution::try_from(executed).map_err(SimulateError::Malformed)?;
        if execution.digest.is_empty() {
            execution.digest = transaction.digest().to_string();
        }
        match execution.failure.clone() {
            None => Ok(execution),
            Some(failure) => Err(SimulateError::Failed {
                failure,
                execution: Box::new(execution),
            }),
        }
    }

    /// Broadcast a signed transaction.
    ///
    /// Refused with [`SubmitError::Disabled`], before anything is sent,
    /// unless this executor was given [`SubmitPolicy::Enabled`]. Also
    /// refused before anything is sent: gas outside the executor's
    /// [`GasLimits`], and signatures that do not verify against exactly these
    /// transaction bytes or that do not include the sender's.
    pub async fn submit(
        &mut self,
        transaction: &Transaction,
        signatures: &[UserSignature],
    ) -> Result<Execution, SubmitError> {
        if self.submit != SubmitPolicy::Enabled {
            return Err(SubmitError::Disabled);
        }
        self.gas_limits
            .check(
                transaction.gas_payment.price,
                transaction.gas_payment.budget,
                None,
            )
            .map_err(SubmitError::GasLimit)?;
        check_signatures(transaction, signatures, &self.sender_aliases)?;
        let digest = transaction.digest().to_string();
        let ambiguous = |cause: String| SubmitError::Ambiguous {
            digest: digest.clone(),
            cause,
        };
        let sent = tokio::time::timeout(
            self.submit_timeout,
            self.transport
                .execute(SubmitPermit::new(), transaction, signatures),
        )
        .await;
        let response = match sent {
            Err(_) => {
                return Err(ambiguous(format!(
                    "no answer within {:?}",
                    self.submit_timeout
                )));
            }
            Ok(Err(status)) if definitely_not_executed(&status) => {
                return Err(SubmitError::Rejected(status));
            }
            Ok(Err(status)) => return Err(ambiguous(status.to_string())),
            Ok(Ok(response)) => response,
        };
        // An answer that cannot be read still means the node took the
        // transaction: only the ledger can say what happened to it.
        let executed = response
            .transaction
            .as_ref()
            .ok_or_else(|| ambiguous("the node's answer had no transaction".to_owned()))?;
        let mut execution =
            Execution::try_from(executed).map_err(|malformed| ambiguous(malformed.to_string()))?;
        if execution.digest.is_empty() {
            execution.digest = digest.clone();
        }
        match execution.failure.clone() {
            None => Ok(execution),
            Some(failure) => Err(SubmitError::Failed {
                failure,
                execution: Box::new(execution),
            }),
        }
    }

    /// Look up a transaction whose submit was ambiguous.
    ///
    /// A transaction with no expiration is never [`Reconciled::Expired`]:
    /// build order transactions with one, so that "not found" becomes final.
    ///
    /// `Expired` rests on two reads, the epoch and then the lookup, and is
    /// only sound if both come from one node: a node already past the
    /// transaction's last epoch has every checkpoint of that epoch. Behind a
    /// load balancer the lookup may reach a node that is behind. Reconcile
    /// against a single node, or ask again before acting on `Expired`.
    pub async fn reconcile(&mut self, transaction: &Transaction) -> Result<Reconciled, Status> {
        let digest = transaction.digest().to_string();
        // Read the epoch first: a transaction not found after the node was
        // already past its last epoch cannot be in an earlier checkpoint the
        // node has yet to see.
        let epoch = self.transport.epoch().await?.epoch;
        if let Some(executed) = self.transport.transaction(&digest).await? {
            let mut execution = Execution::try_from(&executed)
                .map_err(|malformed| Status::data_loss(malformed.to_string()))?;
            if execution.digest.is_empty() {
                execution.digest = digest;
            }
            return Ok(Reconciled::Executed(Box::new(execution)));
        }
        match last_valid_epoch(transaction) {
            Some(last) if epoch > last => Ok(Reconciled::Expired),
            _ => Ok(Reconciled::Pending),
        }
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::SubmitPermit;
    use crate::sui::exec::outcome::testing::executed;
    use crate::sui::exec::transport::{EpochInfo, ObjectInfo, Transport};
    use std::collections::VecDeque;
    use sui_rpc::proto::sui::rpc::v2 as proto;
    use sui_sdk_types::{Address, Digest, Transaction, UserSignature};
    use tonic::Status;

    /// What the fake node does with an `execute`.
    pub(crate) enum Execute {
        Answer(Result<proto::ExecuteTransactionResponse, Status>),
        /// Never answers.
        Hang,
    }

    /// A node that answers from a script and counts what it was asked.
    /// Nothing here opens a socket.
    #[derive(Default)]
    pub(crate) struct FakeNode {
        pub(crate) simulations: VecDeque<Result<proto::SimulateTransactionResponse, Status>>,
        pub(crate) executions: VecDeque<Execute>,
        pub(crate) ledger: Vec<proto::ExecutedTransaction>,
        pub(crate) epoch: u64,
        pub(crate) simulate_calls: usize,
        pub(crate) execute_calls: usize,
        pub(crate) lookup_calls: usize,
    }

    pub(crate) fn execute_response(
        digest: &str,
        error: Option<proto::ExecutionError>,
    ) -> proto::ExecuteTransactionResponse {
        let mut response = proto::ExecuteTransactionResponse::default();
        response.transaction = Some(executed(digest, error));
        response
    }

    pub(crate) fn simulate_response(
        error: Option<proto::ExecutionError>,
    ) -> proto::SimulateTransactionResponse {
        let mut response = proto::SimulateTransactionResponse::default();
        let mut transaction = executed("", error);
        transaction.digest = None;
        response.transaction = Some(transaction);
        response
    }

    impl Transport for FakeNode {
        async fn simulate(
            &mut self,
            _transaction: &Transaction,
        ) -> Result<proto::SimulateTransactionResponse, Status> {
            self.simulate_calls += 1;
            self.simulations
                .pop_front()
                .unwrap_or_else(|| Err(Status::unavailable("no scripted simulation")))
        }

        async fn execute(
            &mut self,
            _permit: SubmitPermit,
            _transaction: &Transaction,
            _signatures: &[UserSignature],
        ) -> Result<proto::ExecuteTransactionResponse, Status> {
            self.execute_calls += 1;
            match self.executions.pop_front() {
                Some(Execute::Answer(answer)) => answer,
                Some(Execute::Hang) => std::future::pending().await,
                None => Err(Status::unavailable("no scripted execution")),
            }
        }

        async fn transaction(
            &mut self,
            digest: &str,
        ) -> Result<Option<proto::ExecutedTransaction>, Status> {
            self.lookup_calls += 1;
            Ok(self
                .ledger
                .iter()
                .find(|transaction| transaction.digest.as_deref() == Some(digest))
                .cloned())
        }

        async fn epoch(&mut self) -> Result<EpochInfo, Status> {
            Ok(EpochInfo {
                epoch: self.epoch,
                reference_gas_price: 100,
            })
        }

        async fn chain_id(&mut self) -> Result<Digest, Status> {
            Ok(Digest::new([9; 32]))
        }

        async fn object(&mut self, _id: Address) -> Result<ObjectInfo, Status> {
            Err(Status::not_found("the fake node holds no objects"))
        }

        async fn sui_address_balance(&mut self, _owner: Address) -> Result<u64, Status> {
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;
    use crate::sui::exec::gas::GasLimits;
    use crate::sui::exec::outcome::testing::{executed, move_abort};
    use crate::sui::exec::ptb::Ptb;
    use crate::sui::exec::signer::{Ed25519Signer, Signer};
    use crate::sui::exec::tx::{GasPaymentSource, GasSettings, ValidDuring, assemble};
    use sui_sdk_types::Digest;

    /// A fixed, public test seed. It holds nothing and must never be funded.
    const TEST_SEED: [u8; 32] = [0x42; 32];

    fn signed(epoch: u64) -> (Transaction, Vec<UserSignature>) {
        let signer = Ed25519Signer::from_secret_key(TEST_SEED);
        let gas = GasSettings {
            price: 100,
            budget: 25_000_000,
            payment: GasPaymentSource::AddressBalance(ValidDuring {
                epoch,
                through_next_epoch: false,
                chain: Digest::new([9; 32]),
                nonce: 1,
            }),
            sponsor: None,
        };
        let transaction = assemble(signer.address(), Ptb::new().finish(), &gas);
        let signature = signer.sign_transaction(&transaction).unwrap();
        (transaction, vec![signature])
    }

    #[test]
    fn an_executor_does_not_broadcast_by_default() {
        assert_eq!(SubmitPolicy::default(), SubmitPolicy::Disabled);
        assert_eq!(
            Executor::new(FakeNode::default()).submit_policy(),
            SubmitPolicy::Disabled
        );
    }

    #[tokio::test]
    async fn submit_is_refused_and_nothing_is_sent_unless_enabled() {
        let (transaction, signatures) = signed(10);
        let mut node = FakeNode::default();
        // The node would accept it: only the policy stands in the way.
        node.executions
            .push_back(Execute::Answer(Ok(execute_response(
                &transaction.digest().to_string(),
                None,
            ))));
        let mut executor = Executor::new(node);
        let refused = executor.submit(&transaction, &signatures).await;
        assert!(matches!(refused, Err(SubmitError::Disabled)), "{refused:?}");
        let node = executor.transport_mut();
        assert_eq!(node.execute_calls, 0);
        assert_eq!(node.executions.len(), 1);
    }

    #[tokio::test]
    async fn disabling_again_refuses_again() {
        let (transaction, signatures) = signed(10);
        let mut executor = Executor::new(FakeNode::default())
            .with_submit_policy(SubmitPolicy::Enabled)
            .with_submit_policy(SubmitPolicy::Disabled);
        let refused = executor.submit(&transaction, &signatures).await;
        assert!(matches!(refused, Err(SubmitError::Disabled)), "{refused:?}");
        assert_eq!(executor.transport().execute_calls, 0);
    }

    #[tokio::test]
    async fn an_enabled_submit_sends_once_and_returns_the_effects() {
        let (transaction, signatures) = signed(10);
        let digest = transaction.digest().to_string();
        let mut node = FakeNode::default();
        node.executions
            .push_back(Execute::Answer(Ok(execute_response(&digest, None))));
        let mut executor = Executor::new(node).with_submit_policy(SubmitPolicy::Enabled);
        let execution = executor.submit(&transaction, &signatures).await.unwrap();
        assert!(execution.succeeded());
        assert_eq!(execution.digest, digest);
        assert_eq!(executor.transport().execute_calls, 1);
    }

    #[tokio::test]
    async fn an_unsigned_transaction_is_not_sent() {
        let (transaction, _) = signed(10);
        let mut executor =
            Executor::new(FakeNode::default()).with_submit_policy(SubmitPolicy::Enabled);
        let refused = executor.submit(&transaction, &[]).await;
        assert!(matches!(refused, Err(SubmitError::Unsigned)), "{refused:?}");
        assert_eq!(executor.transport().execute_calls, 0);
    }

    #[tokio::test]
    async fn a_signature_over_other_bytes_is_refused_and_nothing_is_sent() {
        let (transaction, _) = signed(10);
        // Signed in another epoch: a valid signature, over other bytes.
        let (_, other_signatures) = signed(11);
        let mut executor =
            Executor::new(FakeNode::default()).with_submit_policy(SubmitPolicy::Enabled);
        let refused = executor.submit(&transaction, &other_signatures).await;
        assert!(
            matches!(&refused, Err(SubmitError::BadSignature(why)) if why.contains("does not verify")),
            "{refused:?}"
        );
        assert_eq!(executor.transport().execute_calls, 0);
    }

    #[tokio::test]
    async fn a_signature_that_is_not_the_senders_is_refused() {
        let (transaction, _) = signed(10);
        // A second fixed, public test seed: valid over these bytes, but not
        // the sender's key.
        let stranger = Ed25519Signer::from_secret_key([0x24; 32]);
        let signature = stranger.sign_transaction(&transaction).unwrap();
        let mut executor =
            Executor::new(FakeNode::default()).with_submit_policy(SubmitPolicy::Enabled);
        let refused = executor.submit(&transaction, &[signature]).await;
        assert!(
            matches!(&refused, Err(SubmitError::BadSignature(why)) if why.contains("sender")),
            "{refused:?}"
        );
        assert_eq!(executor.transport().execute_calls, 0);
    }

    #[tokio::test]
    async fn gas_outside_the_limits_is_refused_and_nothing_is_sent() {
        let signer = Ed25519Signer::from_secret_key(TEST_SEED);
        let limits = GasLimits::default();
        for (price, budget) in [
            (limits.max_price + 1, 25_000_000),
            (100, limits.max_budget + 1),
            (u64::MAX, u64::MAX),
        ] {
            let gas = GasSettings {
                price,
                budget,
                payment: GasPaymentSource::AddressBalance(ValidDuring {
                    epoch: 10,
                    through_next_epoch: false,
                    chain: Digest::new([9; 32]),
                    nonce: 1,
                }),
                sponsor: None,
            };
            let transaction = assemble(signer.address(), Ptb::new().finish(), &gas);
            let signature = signer.sign_transaction(&transaction).unwrap();
            let mut executor =
                Executor::new(FakeNode::default()).with_submit_policy(SubmitPolicy::Enabled);
            let refused = executor.submit(&transaction, &[signature]).await;
            assert!(
                matches!(refused, Err(SubmitError::GasLimit(_))),
                "price {price} budget {budget}: {refused:?}"
            );
            assert_eq!(executor.transport().execute_calls, 0);
        }
    }

    #[tokio::test]
    async fn the_limits_are_checked_after_the_policy() {
        // Disabled wins: a disabled executor says so whatever the gas.
        let signer = Ed25519Signer::from_secret_key(TEST_SEED);
        let gas = GasSettings {
            price: u64::MAX,
            budget: u64::MAX,
            payment: GasPaymentSource::Coins {
                objects: vec![],
                epoch: 10,
            },
            sponsor: None,
        };
        let transaction = assemble(signer.address(), Ptb::new().finish(), &gas);
        let mut executor = Executor::new(FakeNode::default());
        let refused = executor.submit(&transaction, &[]).await;
        assert!(matches!(refused, Err(SubmitError::Disabled)), "{refused:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_submit_with_no_answer_is_ambiguous_and_names_the_digest() {
        let (transaction, signatures) = signed(10);
        let mut node = FakeNode::default();
        node.executions.push_back(Execute::Hang);
        let mut executor = Executor::new(node)
            .with_submit_policy(SubmitPolicy::Enabled)
            .with_submit_timeout(Duration::from_secs(3));
        match executor.submit(&transaction, &signatures).await {
            Err(SubmitError::Ambiguous { digest, cause }) => {
                assert_eq!(digest, transaction.digest().to_string());
                assert_eq!(cause, "no answer within 3s");
            }
            other => panic!("expected an ambiguous result, got {other:?}"),
        }
        // Sent once, and not resent: the caller reconciles first.
        assert_eq!(executor.transport().execute_calls, 1);
    }

    #[tokio::test]
    async fn only_a_refusal_before_consensus_is_a_definite_reject() {
        for (status, definite) in [
            (Status::invalid_argument("bad signature"), true),
            // Reported by the transaction driver after it submitted.
            (Status::resource_exhausted("validator overloaded"), false),
            (
                Status::invalid_argument(
                    "Transaction processing aborted (retriable with another submission).",
                ),
                false,
            ),
            (Status::permission_denied("denied"), true),
            (Status::deadline_exceeded("timed out"), false),
            (Status::unavailable("connection reset"), false),
            (Status::internal("oops"), false),
            (Status::unknown("?"), false),
            (Status::cancelled("cancelled"), false),
            (Status::aborted("aborted"), false),
        ] {
            let (transaction, signatures) = signed(10);
            let code = status.code();
            let mut node = FakeNode::default();
            node.executions.push_back(Execute::Answer(Err(status)));
            let mut executor = Executor::new(node).with_submit_policy(SubmitPolicy::Enabled);
            let result = executor.submit(&transaction, &signatures).await;
            match result {
                Err(SubmitError::Rejected(_)) => assert!(definite, "{code:?} is not definite"),
                Err(SubmitError::Ambiguous { ref digest, .. }) => {
                    assert!(!definite, "{code:?} is definite");
                    assert_eq!(digest, &transaction.digest().to_string());
                }
                other => panic!("{code:?} gave {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn an_executed_transaction_that_aborted_is_a_failure_with_its_location() {
        let (transaction, signatures) = signed(10);
        let mut node = FakeNode::default();
        node.executions
            .push_back(Execute::Answer(Ok(execute_response(
                "D",
                Some(move_abort(47, "clearing_house", "execute_limit_order")),
            ))));
        let mut executor = Executor::new(node).with_submit_policy(SubmitPolicy::Enabled);
        match executor.submit(&transaction, &signatures).await {
            Err(SubmitError::Failed { failure, execution }) => {
                assert_eq!(failure.abort.unwrap().code, 47);
                // Gas is charged for a failed transaction.
                assert_eq!(execution.gas.computation_cost, 100_000);
            }
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_unreadable_answer_is_ambiguous_not_a_failure() {
        let (transaction, signatures) = signed(10);
        let mut node = FakeNode::default();
        node.executions.push_back(Execute::Answer(Ok(
            sui_rpc::proto::sui::rpc::v2::ExecuteTransactionResponse::default(),
        )));
        let mut executor = Executor::new(node).with_submit_policy(SubmitPolicy::Enabled);
        let result = executor.submit(&transaction, &signatures).await;
        assert!(
            matches!(result, Err(SubmitError::Ambiguous { .. })),
            "{result:?}"
        );
    }

    #[tokio::test]
    async fn reconciling_finds_a_transaction_that_landed_after_all() {
        let (transaction, _) = signed(10);
        let mut node = FakeNode::default();
        node.epoch = 10;
        node.ledger
            .push(executed(&transaction.digest().to_string(), None));
        let mut executor = Executor::new(node);
        match executor.reconcile(&transaction).await.unwrap() {
            Reconciled::Executed(execution) => assert!(execution.succeeded()),
            other => panic!("expected an executed transaction, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_missing_transaction_is_pending_until_its_last_epoch_is_over() {
        let (transaction, _) = signed(10);
        let mut node = FakeNode::default();
        node.epoch = 10;
        let mut executor = Executor::new(node);
        assert_eq!(
            executor.reconcile(&transaction).await.unwrap(),
            Reconciled::Pending
        );
        executor.transport_mut().epoch = 11;
        assert_eq!(
            executor.reconcile(&transaction).await.unwrap(),
            Reconciled::Expired
        );
        // Reconciling reads; it never sends.
        assert_eq!(executor.transport().execute_calls, 0);
        assert_eq!(executor.transport().lookup_calls, 2);
    }

    #[tokio::test]
    async fn simulation_returns_effects_and_never_executes() {
        let (transaction, _) = signed(10);
        let mut node = FakeNode::default();
        node.simulations.push_back(Ok(simulate_response(None)));
        let mut executor = Executor::new(node);
        let execution = executor.simulate(&transaction).await.unwrap();
        assert!(execution.succeeded());
        // The node returned no digest: it is the transaction's own.
        assert_eq!(execution.digest, transaction.digest().to_string());
        assert_eq!(execution.gas.storage_rebate, 26_293_370);
        assert_eq!(executor.transport().simulate_calls, 1);
        assert_eq!(executor.transport().execute_calls, 0);
    }

    #[tokio::test]
    async fn a_simulated_abort_is_a_typed_error() {
        let (transaction, _) = signed(10);
        let mut node = FakeNode::default();
        node.simulations
            .push_back(Ok(simulate_response(Some(move_abort(
                47,
                "clearing_house",
                "execute_limit_order",
            )))));
        let mut executor = Executor::new(node);
        match executor.simulate(&transaction).await {
            Err(SimulateError::Failed { failure, execution }) => {
                let abort = failure.abort.unwrap();
                assert_eq!(abort.code, 47);
                assert_eq!(abort.module.as_deref(), Some("clearing_house"));
                assert_eq!(abort.function.as_deref(), Some("execute_limit_order"));
                assert_eq!(failure.command, Some(4));
                assert_eq!(execution.gas.computation_cost, 100_000);
            }
            other => panic!("expected a typed failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_refused_simulation_keeps_the_nodes_status() {
        let (transaction, _) = signed(10);
        let mut node = FakeNode::default();
        node.simulations.push_back(Err(Status::invalid_argument(
            "object is not owned by sender",
        )));
        let mut executor = Executor::new(node);
        match executor.simulate(&transaction).await {
            Err(SimulateError::Rpc(status)) => assert_eq!(status.code(), Code::InvalidArgument),
            other => panic!("expected the node's refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn submit_verifies_mldsa65_and_hybrid_multisig_signatures() {
        use crate::sui::exec::signer::{HybridPqMultisigSigner, MlDsa65Signer};

        let pq = MlDsa65Signer::from_seed([0x22; 32]);
        let hybrid = HybridPqMultisigSigner::new(
            Ed25519Signer::from_secret_key(TEST_SEED),
            MlDsa65Signer::from_seed([0x33; 32]),
        );

        for (sender, sig) in [
            (pq.address(), {
                let tx = assemble(
                    pq.address(),
                    Ptb::new().finish(),
                    &GasSettings {
                        price: 100,
                        budget: 25_000_000,
                        payment: GasPaymentSource::AddressBalance(ValidDuring {
                            epoch: 145,
                            through_next_epoch: false,
                            chain: Digest::new([9; 32]),
                            nonce: 1,
                        }),
                        sponsor: None,
                    },
                );
                let s = pq.sign_transaction(&tx).unwrap();
                (tx, s)
            }),
            (hybrid.address(), {
                let tx = assemble(
                    hybrid.address(),
                    Ptb::new().finish(),
                    &GasSettings {
                        price: 100,
                        budget: 25_000_000,
                        payment: GasPaymentSource::AddressBalance(ValidDuring {
                            epoch: 145,
                            through_next_epoch: false,
                            chain: Digest::new([9; 32]),
                            nonce: 2,
                        }),
                        sponsor: None,
                    },
                );
                let s = hybrid.sign_transaction(&tx).unwrap();
                (tx, s)
            }),
        ] {
            let (tx, signature) = sig;
            assert_eq!(tx.sender, sender);
            let digest = tx.digest().to_string();
            let mut node = FakeNode::default();
            node.executions
                .push_back(Execute::Answer(Ok(execute_response(&digest, None))));
            let mut executor = Executor::new(node).with_submit_policy(SubmitPolicy::Enabled);
            let execution = executor.submit(&tx, &[signature]).await.unwrap();
            assert!(execution.succeeded());
            assert_eq!(executor.transport().execute_calls, 1);
        }
    }

    #[tokio::test]
    async fn submit_accepts_aliased_mldsa65_signer_only_when_alias_is_configured() {
        use crate::sui::exec::signer::MlDsa65Signer;

        let existing_sender = Address::new([0xAA; 32]);
        let pq_alias = MlDsa65Signer::from_seed([0x44; 32]).with_sender_address(existing_sender);
        let tx = assemble(
            pq_alias.address(),
            Ptb::new().finish(),
            &GasSettings {
                price: 100,
                budget: 25_000_000,
                payment: GasPaymentSource::AddressBalance(ValidDuring {
                    epoch: 145,
                    through_next_epoch: false,
                    chain: Digest::new([9; 32]),
                    nonce: 3,
                }),
                sponsor: None,
            },
        );
        let sig = pq_alias.sign_transaction(&tx).unwrap();

        // Without configuring the alias, local verification refuses the mismatch.
        let mut unconfigured =
            Executor::new(FakeNode::default()).with_submit_policy(SubmitPolicy::Enabled);
        let refused = unconfigured.submit(&tx, std::slice::from_ref(&sig)).await;
        assert!(
            matches!(&refused, Err(SubmitError::BadSignature(why)) if why.contains("sender")),
            "{refused:?}"
        );

        // With the alias explicitly declared, local verification succeeds.
        let digest = tx.digest().to_string();
        let mut node = FakeNode::default();
        node.executions
            .push_back(Execute::Answer(Ok(execute_response(&digest, None))));
        let mut configured = Executor::new(node)
            .with_submit_policy(SubmitPolicy::Enabled)
            .with_sender_alias(existing_sender, pq_alias.key_address());
        let execution = configured.submit(&tx, &[sig]).await.unwrap();
        assert!(execution.succeeded());
    }
}
