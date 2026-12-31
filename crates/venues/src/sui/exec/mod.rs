//! Building, signing, simulating, and submitting Sui transactions.
//!
//! Nothing in this crate broadcasts unless the caller asks it to; tests and
//! examples only build and simulate.
//!
//! - [`ptb`] builds a programmable transaction from typed commands.
//! - [`tx`] wraps it with a sender, gas, and an expiration.
//! - [`gas`] resolves the gas price and keeps concurrent transactions from
//!   sharing a gas coin, or from overdrawing an address balance.
//! - [`signer`] signs with a key the caller supplies.
//! - [`executor`] runs a transaction through the node's transaction
//!   simulation, and submits one only where the caller has enabled it.
//!
//! "Transaction simulation" here is the node's `SimulateTransaction` RPC,
//! which executes nothing. It is not a strategy simulation.

pub mod executor;
pub mod gas;
pub mod outcome;
pub mod ptb;
pub mod signer;
pub mod transport;
pub mod tx;

pub use executor::{Executor, Reconciled, SimulateError, SubmitError, SubmitPermit, SubmitPolicy};
pub use gas::{
    AddressBalanceGas, BudgetLease, GasCoin, GasCoinLease, GasCoinPool, GasError, GasLimits,
    PriorityFee, apply_net_gas_cost, gas_price,
};
pub use outcome::{
    BalanceChange, Event, Execution, ExecutionFailure, GasUsed, MoveAbort, ObjectChange,
};
pub use ptb::{MoveTarget, Ptb, PtbError, SharedObject};
pub use signer::{
    Ed25519Signer, HybridPqMultisigSigner, MlDsa65Signer, SignError, Signer, SuiAccountSigner,
};
pub use transport::{EpochInfo, GrpcTransport, Json, ObjectInfo, ObjectOwner, Transport};
pub use tx::{
    GasPaymentSource, GasSettings, ValidDuring, assemble, assemble_address_balance,
    transaction_bytes,
};

// BCS as the SDK writes it, for a caller's own pure values and events, and
// the SDK's types beyond the common ones below.
//
// `sui_rpc` is intentionally NOT re-exported so no downstream crate can reach
// `Client` or `TransactionExecutionServiceClient::execute_transaction` directly.
pub use bcs;
pub use sui_sdk_types;
pub use tonic;

/// Passive `sui.rpc.v2` protobuf message types needed to implement [`Transport`]
/// (e.g. scripted mock transports in tests). Excludes gRPC service clients and
/// `sui_rpc::Client`.
pub mod rpc_proto {
    pub use sui_rpc::proto::sui::rpc::v2::{
        BalanceChange, Bcs, ChangedObject, Event, ExecuteTransactionResponse, ExecutedTransaction,
        ExecutionError, ExecutionStatus, GasCostSummary, MoveAbort, MoveLocation, Object, Owner,
        SimulateTransactionResponse, TransactionEffects, TransactionEvents, execution_error, owner,
    };
}

// The types every caller needs, so a venue adapter depends on this crate
// alone and never on a second copy of the SDK.
pub use sui_sdk_types::{
    Address, Argument, Digest, Identifier, ObjectReference, ProgrammableTransaction,
    SignatureScheme, StructTag, Transaction, TransactionExpiration, TransactionKind, TypeTag,
    UserSignature,
};
