//! What a transaction did: its effects, events, and, when it failed, where.

use std::fmt;
use std::str::FromStr;
use sui_rpc::proto::sui::rpc::v2 as proto;
use sui_sdk_types::{Address, Digest, ObjectReference, TypeTag};

/// Where a Move abort was raised.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MoveAbort {
    /// The module's own error code.
    pub code: u64,
    /// The package the aborting module was loaded from. Calls go to the
    /// latest package, so this is that package, not the one types name.
    pub package: Option<String>,
    pub module: Option<String>,
    /// The function whose code aborted, which may be private and several
    /// calls below the function the transaction named.
    pub function: Option<String>,
    pub instruction: Option<u32>,
}

/// Why a transaction's execution failed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecutionFailure {
    /// The node's error kind, such as `MOVE_ABORT` or `INSUFFICIENT_GAS`.
    pub kind: String,
    pub description: Option<String>,
    /// The index of the command that failed.
    pub command: Option<u64>,
    pub abort: Option<MoveAbort>,
}

impl fmt::Display for ExecutionFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.kind)?;
        if let Some(abort) = &self.abort {
            write!(
                f,
                " {} in {}::{}::{}",
                abort.code,
                abort.package.as_deref().unwrap_or("?"),
                abort.module.as_deref().unwrap_or("?"),
                abort.function.as_deref().unwrap_or("?"),
            )?;
        }
        if let Some(command) = self.command {
            write!(f, " (command {command})")?;
        }
        if let Some(description) = &self.description {
            write!(f, ": {description}")?;
        }
        Ok(())
    }
}

/// Gas charged, in MIST.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GasUsed {
    pub computation_cost: u64,
    pub storage_cost: u64,
    pub storage_rebate: u64,
    pub non_refundable_storage_fee: u64,
}

impl GasUsed {
    /// What the gas owner pays: charges less the rebate. Negative when the
    /// transaction freed more storage than it used.
    pub fn net_cost(&self) -> i64 {
        (i128::from(self.computation_cost) + i128::from(self.storage_cost)
            - i128::from(self.storage_rebate))
        .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
    }
}

/// One Move event.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Event {
    /// The full Move type. It names the package that first defined the
    /// event, whichever version was called.
    pub event_type: String,
    pub sender: Option<String>,
    /// The event's BCS bytes.
    pub contents: Vec<u8>,
}

/// An object the transaction wrote or removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectChange {
    pub object_id: Address,
    /// The object after the transaction; `None` if it no longer exists.
    pub output: Option<ObjectReference>,
}

/// Net coin balance delta observed for one address during simulation or execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BalanceChange {
    pub address: Address,
    /// Coin type string reported by the Sui node (e.g. `0x2::sui::SUI`).
    pub coin_type: String,
    /// Signed net change in smallest coin base units (positive = received, negative = spent).
    pub amount: i128,
}

impl BalanceChange {
    /// Returns `true` when `self.coin_type` refers to the same canonical Move type
    /// as `coin_type` (handling short vs zero-padded addresses such as `0x2` vs `0x000...0002`).
    pub fn matches_coin_type(&self, coin_type: &TypeTag) -> bool {
        if let Ok(parsed) = TypeTag::from_str(&self.coin_type) {
            return &parsed == coin_type;
        }
        self.coin_type == coin_type.to_string()
    }
}

/// A transaction's effects, from transaction simulation or from execution.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Execution {
    /// The transaction's digest, base58. Empty from a node that did not
    /// return one.
    pub digest: String,
    /// `None` when the transaction succeeded.
    pub failure: Option<ExecutionFailure>,
    pub gas: GasUsed,
    pub events: Vec<Event>,
    pub changed_objects: Vec<ObjectChange>,
    /// Net coin balance deltas reported by the node (empty when omitted by a mock/node).
    pub balance_changes: Vec<BalanceChange>,
    /// The checkpoint that includes the transaction, once it is in one.
    pub checkpoint: Option<u64>,
    /// The checkpoint's time, in milliseconds since the Unix epoch.
    pub timestamp_ms: Option<u64>,
}

impl Execution {
    pub fn succeeded(&self) -> bool {
        self.failure.is_none()
    }

    /// The reference of `object_id` after the transaction, if it wrote it.
    pub fn changed_object(&self, object_id: &Address) -> Option<ObjectReference> {
        self.changed_objects
            .iter()
            .find(|change| &change.object_id == object_id)
            .and_then(|change| change.output.clone())
    }

    /// The events of one Move type, by its full name.
    pub fn events_of<'a>(&'a self, event_type: &'a str) -> impl Iterator<Item = &'a Event> {
        self.events
            .iter()
            .filter(move |event| event.event_type == event_type)
    }

    /// Net balance change for `(owner, coin_type)` when `balance_changes` were reported.
    ///
    /// Returns `None` when `self.balance_changes` is empty (e.g. a mock transport that
    /// does not populate balance deltas). When `balance_changes` is non-empty, returns
    /// `Some(sum)` (which is `Some(0)` if `owner` received none of `coin_type`).
    pub fn balance_delta_for(&self, owner: Address, coin_type: &TypeTag) -> Option<i128> {
        if self.balance_changes.is_empty() {
            return None;
        }
        let mut total = 0i128;
        for change in &self.balance_changes {
            if change.address == owner && change.matches_coin_type(coin_type) {
                total = total.saturating_add(change.amount);
            }
        }
        Some(total)
    }
}

/// A response that lacks what was asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Malformed(pub &'static str);

impl fmt::Display for Malformed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the node's response is missing {}", self.0)
    }
}

impl std::error::Error for Malformed {}

/// The read mask every simulate, execute, and lookup asks for: exactly what
/// [`Execution`] is built from.
pub(crate) fn execution_mask(prefix: &str) -> prost_types::FieldMask {
    prost_types::FieldMask {
        paths: [
            "digest",
            "effects.status",
            "effects.gas_used",
            "effects.changed_objects",
            "events.events.event_type",
            "events.events.sender",
            "events.events.contents",
            "balance_changes",
            "checkpoint",
            "timestamp",
        ]
        .iter()
        .map(|path| format!("{prefix}{path}"))
        .collect(),
    }
}

fn failure_from(error: &proto::ExecutionError) -> ExecutionFailure {
    use proto::execution_error::ErrorDetails;
    let abort = match &error.error_details {
        Some(ErrorDetails::Abort(abort)) => {
            let location = abort.location.as_ref();
            Some(MoveAbort {
                code: abort.abort_code.unwrap_or_default(),
                package: location.and_then(|at| at.package.clone()),
                module: location.and_then(|at| at.module.clone()),
                function: location.and_then(|at| at.function_name.clone()),
                instruction: location.and_then(|at| at.instruction),
            })
        }
        _ => None,
    };
    ExecutionFailure {
        kind: error.kind().as_str_name().to_owned(),
        description: error.description.clone(),
        command: error.command,
        abort,
    }
}

fn change_from(change: &proto::ChangedObject) -> Option<ObjectChange> {
    let object_id = Address::from_str(change.object_id.as_deref()?).ok()?;
    let output = match (change.output_version, change.output_digest.as_deref()) {
        (Some(version), Some(digest)) => Digest::from_base58(digest)
            .ok()
            .map(|digest| ObjectReference::new(object_id, version, digest)),
        _ => None,
    };
    Some(ObjectChange { object_id, output })
}

fn balance_change_from(change: &proto::BalanceChange) -> Option<BalanceChange> {
    let address = Address::from_str(change.address.as_deref()?).ok()?;
    let coin_type = change.coin_type.clone()?;
    let amount = change.amount.as_deref()?.parse::<i128>().ok()?;
    Some(BalanceChange {
        address,
        coin_type,
        amount,
    })
}

impl TryFrom<&proto::ExecutedTransaction> for Execution {
    type Error = Malformed;

    fn try_from(transaction: &proto::ExecutedTransaction) -> Result<Self, Malformed> {
        let effects = transaction.effects.as_ref().ok_or(Malformed("effects"))?;
        let status = effects.status.as_ref().ok_or(Malformed("effects.status"))?;
        let failure = match (status.success, &status.error) {
            (Some(true), _) => None,
            (_, Some(error)) => Some(failure_from(error)),
            (Some(false), None) => Some(ExecutionFailure {
                kind: "EXECUTION_ERROR_KIND_UNKNOWN".to_owned(),
                ..ExecutionFailure::default()
            }),
            (None, None) => return Err(Malformed("effects.status.success")),
        };
        let gas = effects.gas_used.as_ref();
        let gas = GasUsed {
            computation_cost: gas.and_then(|gas| gas.computation_cost).unwrap_or_default(),
            storage_cost: gas.and_then(|gas| gas.storage_cost).unwrap_or_default(),
            storage_rebate: gas.and_then(|gas| gas.storage_rebate).unwrap_or_default(),
            non_refundable_storage_fee: gas
                .and_then(|gas| gas.non_refundable_storage_fee)
                .unwrap_or_default(),
        };
        let events = transaction
            .events
            .iter()
            .flat_map(|events| &events.events)
            .map(|event| Event {
                event_type: event.event_type.clone().unwrap_or_default(),
                sender: event.sender.clone(),
                contents: event
                    .contents
                    .as_ref()
                    .and_then(|bcs| bcs.value.as_ref())
                    .map(|bytes| bytes.to_vec())
                    .unwrap_or_default(),
            })
            .collect();
        let timestamp_ms = transaction.timestamp.as_ref().and_then(|at| {
            let seconds = u64::try_from(at.seconds).ok()?;
            let millis = u64::try_from(at.nanos / 1_000_000).ok()?;
            seconds.checked_mul(1_000)?.checked_add(millis)
        });
        Ok(Self {
            digest: transaction.digest.clone().unwrap_or_default(),
            failure,
            gas,
            events,
            changed_objects: effects
                .changed_objects
                .iter()
                .filter_map(change_from)
                .collect(),
            balance_changes: transaction
                .balance_changes
                .iter()
                .filter_map(balance_change_from)
                .collect(),
            checkpoint: transaction.checkpoint,
            timestamp_ms,
        })
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// An executed transaction as a node reports it.
    pub(crate) fn executed(
        digest: &str,
        error: Option<proto::ExecutionError>,
    ) -> proto::ExecutedTransaction {
        let mut status = proto::ExecutionStatus::default();
        status.success = Some(error.is_none());
        status.error = error;
        let mut gas = proto::GasCostSummary::default();
        gas.computation_cost = Some(100_000);
        gas.storage_cost = Some(26_296_000);
        gas.storage_rebate = Some(26_293_370);
        gas.non_refundable_storage_fee = Some(2_630);
        let mut effects = proto::TransactionEffects::default();
        effects.status = Some(status);
        effects.gas_used = Some(gas);
        let mut transaction = proto::ExecutedTransaction::default();
        transaction.digest = Some(digest.to_owned());
        transaction.effects = Some(effects);
        transaction
    }

    pub(crate) fn move_abort(code: u64, module: &str, function: &str) -> proto::ExecutionError {
        let mut location = proto::MoveLocation::default();
        location.package = Some(format!("0x{}", "e5".repeat(32)));
        location.module = Some(module.to_owned());
        location.function_name = Some(function.to_owned());
        location.instruction = Some(326);
        let mut abort = proto::MoveAbort::default();
        abort.abort_code = Some(code);
        abort.location = Some(location);
        let mut error = proto::ExecutionError::default();
        error.command = Some(4);
        error.kind = Some(proto::execution_error::ExecutionErrorKind::MoveAbort as i32);
        error.error_details = Some(proto::execution_error::ErrorDetails::Abort(abort));
        error
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn a_successful_transaction_reports_gas_events_and_written_objects() {
        let mut transaction = executed("Digest1", None);
        let mut event = proto::Event::default();
        event.event_type = Some("0x3::events::PostedOrder".to_owned());
        let mut contents = proto::Bcs::default();
        contents.value = Some(vec![1, 2, 3].into());
        event.contents = Some(contents);
        let mut events = proto::TransactionEvents::default();
        events.events = vec![event];
        transaction.events = Some(events);
        let mut change = proto::ChangedObject::default();
        change.object_id = Some(Address::new([7; 32]).to_string());
        change.output_version = Some(12);
        change.output_digest = Some(Digest::new([8; 32]).to_base58());
        let mut deleted = proto::ChangedObject::default();
        deleted.object_id = Some(Address::new([6; 32]).to_string());
        transaction.effects.as_mut().unwrap().changed_objects = vec![change, deleted];
        transaction.checkpoint = Some(42);
        transaction.timestamp = Some(prost_types::Timestamp {
            seconds: 1_796_792_597,
            nanos: 381_000_000,
        });

        let execution = Execution::try_from(&transaction).unwrap();
        assert!(execution.succeeded());
        assert_eq!(execution.digest, "Digest1");
        assert_eq!(execution.gas.computation_cost, 100_000);
        assert_eq!(execution.gas.net_cost(), 100_000 + 26_296_000 - 26_293_370);
        assert_eq!(
            execution
                .events_of("0x3::events::PostedOrder")
                .map(|event| event.contents.clone())
                .collect::<Vec<_>>(),
            vec![vec![1, 2, 3]]
        );
        assert_eq!(
            execution.changed_object(&Address::new([7; 32])),
            Some(ObjectReference::new(
                Address::new([7; 32]),
                12,
                Digest::new([8; 32])
            ))
        );
        assert_eq!(execution.changed_object(&Address::new([6; 32])), None);
        assert_eq!(execution.checkpoint, Some(42));
        assert_eq!(execution.timestamp_ms, Some(1_796_792_597_381));
    }

    #[test]
    fn a_move_abort_keeps_its_code_and_location() {
        let transaction = executed(
            "Digest2",
            Some(move_abort(47, "clearing_house", "execute_limit_order")),
        );
        let execution = Execution::try_from(&transaction).unwrap();
        let failure = execution.failure.unwrap();
        assert_eq!(failure.kind, "MOVE_ABORT");
        assert_eq!(failure.command, Some(4));
        assert_eq!(
            failure.abort,
            Some(MoveAbort {
                code: 47,
                package: Some(format!("0x{}", "e5".repeat(32))),
                module: Some("clearing_house".to_owned()),
                function: Some("execute_limit_order".to_owned()),
                instruction: Some(326),
            })
        );
        assert_eq!(
            failure.to_string(),
            format!(
                "MOVE_ABORT 47 in 0x{}::clearing_house::execute_limit_order (command 4)",
                "e5".repeat(32)
            )
        );
    }

    #[test]
    fn a_failure_without_an_abort_keeps_its_kind() {
        let mut error = proto::ExecutionError::default();
        error.kind = Some(proto::execution_error::ExecutionErrorKind::InsufficientGas as i32);
        let execution = Execution::try_from(&executed("Digest3", Some(error))).unwrap();
        let failure = execution.failure.unwrap();
        assert_eq!(failure.kind, "INSUFFICIENT_GAS");
        assert_eq!(failure.abort, None);
    }

    #[test]
    fn a_response_without_effects_is_malformed() {
        let transaction = proto::ExecutedTransaction::default();
        assert_eq!(Execution::try_from(&transaction), Err(Malformed("effects")));
    }

    #[test]
    fn a_rebate_above_the_charges_is_a_negative_cost() {
        let gas = GasUsed {
            computation_cost: 100,
            storage_cost: 0,
            storage_rebate: 500,
            non_refundable_storage_fee: 5,
        };
        assert_eq!(gas.net_cost(), -400);
    }

    #[test]
    fn balance_changes_decode_and_match_canonical_coin_types() {
        let owner = Address::new([0x11; 32]);
        let sui = TypeTag::from_str(
            "0x0000000000000000000000000000000000000000000000000000000000000002::sui::SUI",
        )
        .unwrap();
        let usdc = TypeTag::from_str(&format!("0x{}::usdc::USDC", "dd".repeat(32))).unwrap();

        let mut tx = executed("DigestBal", None);
        let mut bc = proto::BalanceChange::default();
        bc.address = Some(owner.to_string());
        bc.coin_type = Some("0x2::sui::SUI".to_owned());
        bc.amount = Some("49750000000".to_owned());
        tx.balance_changes = vec![bc];

        let execution = Execution::try_from(&tx).unwrap();
        assert_eq!(
            execution.balance_delta_for(owner, &sui),
            Some(49_750_000_000)
        );
        assert_eq!(execution.balance_delta_for(owner, &usdc), Some(0));
        assert_eq!(
            execution.balance_delta_for(Address::new([0x22; 32]), &sui),
            Some(0)
        );
    }
}
