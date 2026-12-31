//! Programmable transactions built from typed commands.
//!
//! `sui-transaction-builder` 0.5.0 exists, but its offline `try_build`
//! refuses a transaction with no gas objects, which is exactly what paying
//! gas from an address balance sends, and its online `build` simulates every
//! transaction to select gas. An order needs neither, so this is a thin
//! layer over the `sui-sdk-types` transaction types: inputs in the order
//! first used, each object named once, commands in the order added.

use serde::Serialize;
use std::collections::HashMap;
use std::fmt;
use sui_sdk_types::{
    Address, Argument, Command, Identifier, Input, MakeMoveVector, MoveCall, Mutability,
    ObjectReference, ProgrammableTransaction, SharedInput, SplitCoins, TypeTag,
};

/// A consensus-versioned object as a transaction names it: a shared object,
/// or a party object (one address's, versioned by consensus) by the version
/// it became one at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SharedObject {
    pub id: Address,
    /// The version the object was shared at; for a party object, its start
    /// version.
    pub initial_shared_version: u64,
}

/// A Move function: the package to call, which is the latest published
/// version, not the one its types name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MoveTarget {
    pub package: Address,
    pub module: Identifier,
    pub function: Identifier,
}

impl MoveTarget {
    /// A target from names known to be valid identifiers.
    ///
    /// # Panics
    ///
    /// If `module` or `function` is not a Move identifier.
    pub fn new(package: Address, module: &str, function: &str) -> Self {
        Self {
            package,
            module: Identifier::new(module).expect("module is a Move identifier"),
            function: Identifier::new(function).expect("function is a Move identifier"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PtbError {
    /// Inputs and commands are indexed by `u16`.
    TooManyInputs,
    TooManyCommands,
    /// A pure value could not be written as BCS.
    Bcs(String),
    /// One object named twice in ways a transaction cannot hold together.
    ConflictingObject(Address),
}

impl fmt::Display for PtbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyInputs => f.write_str("a transaction holds at most 65536 inputs"),
            Self::TooManyCommands => f.write_str("a transaction holds at most 65536 commands"),
            Self::Bcs(reason) => write!(f, "cannot write a pure input as BCS: {reason}"),
            Self::ConflictingObject(id) => {
                write!(f, "object {id} is named twice with different versions")
            }
        }
    }
}

impl std::error::Error for PtbError {}

/// A programmable transaction under construction.
#[derive(Default)]
pub struct Ptb {
    inputs: Vec<Input>,
    commands: Vec<Command>,
    /// Where each object already sits among the inputs: a transaction may
    /// name an object once.
    objects: HashMap<Address, u16>,
}

impl Ptb {
    pub fn new() -> Self {
        Self::default()
    }

    fn push_input(&mut self, input: Input) -> Result<Argument, PtbError> {
        let index = u16::try_from(self.inputs.len()).map_err(|_| PtbError::TooManyInputs)?;
        self.inputs.push(input);
        Ok(Argument::Input(index))
    }

    /// A Move value as its BCS bytes. Each call adds an input: two equal
    /// values are two inputs, as the type of a pure input is only fixed by
    /// the parameter it is passed to.
    pub fn pure<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<Argument, PtbError> {
        let bytes = bcs::to_bytes(value).map_err(|err| PtbError::Bcs(err.to_string()))?;
        self.push_input(Input::Pure(bytes))
    }

    /// A shared or party object. Naming it again returns the same input, made
    /// mutable if either use asks for that.
    pub fn shared(&mut self, object: SharedObject, mutable: bool) -> Result<Argument, PtbError> {
        if let Some(&index) = self.objects.get(&object.id) {
            let Input::Shared(existing) = &self.inputs[usize::from(index)] else {
                return Err(PtbError::ConflictingObject(object.id));
            };
            if existing.version() != object.initial_shared_version {
                return Err(PtbError::ConflictingObject(object.id));
            }
            if mutable && existing.mutability() == Mutability::Immutable {
                self.inputs[usize::from(index)] = Input::Shared(SharedInput::new(
                    object.id,
                    object.initial_shared_version,
                    true,
                ));
            }
            return Ok(Argument::Input(index));
        }
        let argument = self.push_input(Input::Shared(SharedInput::new(
            object.id,
            object.initial_shared_version,
            mutable,
        )))?;
        if let Argument::Input(index) = argument {
            self.objects.insert(object.id, index);
        }
        Ok(argument)
    }

    /// An address-owned or immutable object at an exact version.
    pub fn owned(&mut self, reference: ObjectReference) -> Result<Argument, PtbError> {
        let id = *reference.object_id();
        if let Some(&index) = self.objects.get(&id) {
            return match &self.inputs[usize::from(index)] {
                Input::ImmutableOrOwned(existing) if *existing == reference => {
                    Ok(Argument::Input(index))
                }
                _ => Err(PtbError::ConflictingObject(id)),
            };
        }
        let argument = self.push_input(Input::ImmutableOrOwned(reference))?;
        if let Argument::Input(index) = argument {
            self.objects.insert(id, index);
        }
        Ok(argument)
    }

    fn push_command(&mut self, command: Command) -> Result<Argument, PtbError> {
        let index = u16::try_from(self.commands.len()).map_err(|_| PtbError::TooManyCommands)?;
        self.commands.push(command);
        Ok(Argument::Result(index))
    }

    /// A Move call. The result names the call's single return value; take
    /// one of several with [`nested`].
    pub fn move_call(
        &mut self,
        target: &MoveTarget,
        type_arguments: Vec<TypeTag>,
        arguments: Vec<Argument>,
    ) -> Result<Argument, PtbError> {
        self.push_command(Command::MoveCall(MoveCall {
            package: target.package,
            module: target.module.clone(),
            function: target.function.clone(),
            type_arguments,
            arguments,
        }))
    }

    /// A `vector<T>` of the given elements. `element_type` is required for
    /// an empty vector or one of pure values.
    pub fn make_move_vec(
        &mut self,
        element_type: Option<TypeTag>,
        elements: Vec<Argument>,
    ) -> Result<Argument, PtbError> {
        self.push_command(Command::MakeMoveVector(MakeMoveVector {
            type_: element_type,
            elements,
        }))
    }

    /// Splits exact `amounts` out of `coin`, returning a command result whose
    /// nested outputs `0..amounts.len()` are the newly split `Coin<T>` values
    /// while `coin` retains the unspent remainder.
    pub fn split_coins(
        &mut self,
        coin: Argument,
        amounts: Vec<Argument>,
    ) -> Result<Argument, PtbError> {
        self.push_command(Command::SplitCoins(SplitCoins { coin, amounts }))
    }

    pub fn command_count(&self) -> usize {
        self.commands.len()
    }

    pub fn finish(self) -> ProgrammableTransaction {
        ProgrammableTransaction {
            inputs: self.inputs,
            commands: self.commands,
        }
    }
}

/// One return value of a command that returns several.
///
/// # Panics
///
/// If `result` is not a command's result.
pub fn nested(result: Argument, index: u16) -> Argument {
    match result {
        Argument::Result(command) => Argument::NestedResult(command, index),
        other => panic!("{other:?} is not a command result"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(byte: u8, version: u64) -> SharedObject {
        SharedObject {
            id: Address::new([byte; 32]),
            initial_shared_version: version,
        }
    }

    #[test]
    fn an_object_named_twice_is_one_input_and_stays_mutable() {
        let mut ptb = Ptb::new();
        let read = ptb.shared(object(1, 7), false).unwrap();
        let other = ptb.shared(object(2, 9), false).unwrap();
        let write = ptb.shared(object(1, 7), true).unwrap();
        let read_again = ptb.shared(object(1, 7), false).unwrap();
        assert_eq!(read, Argument::Input(0));
        assert_eq!(other, Argument::Input(1));
        assert_eq!(write, read);
        assert_eq!(read_again, read);
        let built = ptb.finish();
        assert_eq!(
            built.inputs,
            vec![
                Input::Shared(SharedInput::new(Address::new([1; 32]), 7, true)),
                Input::Shared(SharedInput::new(Address::new([2; 32]), 9, false)),
            ]
        );
    }

    #[test]
    fn an_object_named_with_two_versions_is_refused() {
        let mut ptb = Ptb::new();
        ptb.shared(object(1, 7), false).unwrap();
        assert_eq!(
            ptb.shared(object(1, 8), false),
            Err(PtbError::ConflictingObject(Address::new([1; 32])))
        );
    }

    #[test]
    fn equal_pure_values_stay_separate_inputs() {
        let mut ptb = Ptb::new();
        let none: Option<u64> = None;
        assert_eq!(ptb.pure(&false).unwrap(), Argument::Input(0));
        assert_eq!(ptb.pure(&none).unwrap(), Argument::Input(1));
        let built = ptb.finish();
        // `false` and `None` are the same byte; only the parameter tells them apart.
        assert_eq!(
            built.inputs,
            vec![Input::Pure(vec![0]), Input::Pure(vec![0])]
        );
    }

    #[test]
    fn commands_are_numbered_in_the_order_added() {
        let mut ptb = Ptb::new();
        let target = MoveTarget::new(Address::TWO, "clock", "timestamp_ms");
        let ids = [ptb.pure(&1u128).unwrap(), ptb.pure(&2u128).unwrap()];
        let vector = ptb
            .make_move_vec(Some(TypeTag::U128), ids.to_vec())
            .unwrap();
        let call = ptb.move_call(&target, vec![], vec![vector]).unwrap();
        assert_eq!(vector, Argument::Result(0));
        assert_eq!(call, Argument::Result(1));
        assert_eq!(nested(call, 1), Argument::NestedResult(1, 1));
        assert_eq!(ptb.command_count(), 2);
    }

    #[test]
    fn split_coins_emits_split_command_referencing_coin_and_amounts() {
        let mut ptb = Ptb::new();
        let coin = ptb
            .owned(ObjectReference::new(
                Address::new([3; 32]),
                1,
                sui_sdk_types::Digest::new([4; 32]),
            ))
            .unwrap();
        let amount = ptb.pure(&500u64).unwrap();
        let split = ptb.split_coins(coin, vec![amount]).unwrap();
        assert_eq!(split, Argument::Result(0));
        assert_eq!(nested(split, 0), Argument::NestedResult(0, 0));
        let built = ptb.finish();
        assert_eq!(
            built.commands,
            vec![Command::SplitCoins(SplitCoins {
                coin,
                amounts: vec![amount],
            })]
        );
    }
}
