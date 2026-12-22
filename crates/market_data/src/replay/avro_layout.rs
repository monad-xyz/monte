//! Check a direct reader's assumptions once per Avro file. Compare the
//! compiled encoding, including field and variant order, so a different
//! writer layout falls back to the named-field reader in Segments::rows_with.
use crate::avro_decode::{
    CompiledSchema, DecodeResult, Node, enum_index_out_of_range, read_long,
    union_index_out_of_range,
};
use monte_core::Side;

pub(super) enum Layout {
    Null,
    Long,
    Double,
    Bytes,
    String,
    Fixed(usize),
    Enum(&'static [&'static str]),
    Record(&'static [(&'static str, Layout)]),
    Union(&'static [Layout]),
    Array(&'static Layout),
}

impl Layout {
    pub(super) fn matches(&self, schema: &CompiledSchema) -> bool {
        self.at(&schema.plan, schema.root)
    }

    fn at(&self, plan: &[Node], index: usize) -> bool {
        match (self, &plan[index]) {
            (Self::Null, Node::Null)
            | (Self::Long, Node::Long)
            | (Self::Double, Node::Double)
            | (Self::Bytes, Node::Bytes)
            | (Self::String, Node::String) => true,
            (Self::Fixed(n), Node::Fixed(size)) => n == size,
            (Self::Enum(names), Node::Enum(symbols)) => symbols.as_slice() == *names,
            (Self::Array(item), Node::Array(node)) => item.at(plan, *node),
            (Self::Union(layouts), Node::Union(nodes)) => {
                layouts.len() == nodes.len()
                    && layouts
                        .iter()
                        .zip(nodes)
                        .all(|(layout, node)| layout.at(plan, *node))
            }
            (Self::Record(fields), Node::Record(nodes)) => {
                fields.len() == nodes.len()
                    && fields
                        .iter()
                        .zip(nodes)
                        .all(|((name, layout), (field, node))| {
                            field == name && layout.at(plan, *node)
                        })
            }
            _ => false,
        }
    }
}

pub(super) const SIDE: Layout = Layout::Enum(&["Reserved0", "Buy", "Sell"]);

pub(super) fn side(input: &mut &[u8]) -> DecodeResult<Side> {
    match read_long(input)? {
        1 => Ok(Side::Buy),
        2 => Ok(Side::Sell),
        i => Err(enum_index_out_of_range(i)),
    }
}

/// Only for a two-branch union with null first.
pub(super) fn optional<T>(
    input: &mut &[u8],
    read: impl FnOnce(&mut &[u8]) -> DecodeResult<T>,
) -> DecodeResult<Option<T>> {
    match read_long(input)? {
        0 => Ok(None),
        1 => read(input).map(Some),
        i => Err(union_index_out_of_range(i)),
    }
}

#[cfg(test)]
pub(super) fn check_rows<T, P>(
    path: &std::path::Path,
    compile: impl FnOnce(&CompiledSchema) -> Option<P>,
    decode: impl FnMut(&P, &CompiledSchema, &mut &[u8]) -> DecodeResult<T>,
) where
    T: serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let expected: Vec<T> = crate::avro_decode::read_all(path).unwrap();
    assert!(!expected.is_empty());
    let mut index = 0;
    crate::avro_decode::read_rows_with(
        path,
        |schema| Some(compile(schema).expect("fixture must use the direct decoder")),
        decode,
        |row| {
            assert_eq!(row, expected[index], "row {index}");
            index += 1;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(index, expected.len());
}

#[cfg(test)]
mod tests {
    use super::*;
    use Layout::*;

    #[test]
    fn field_and_branch_order_must_match() {
        let schema = CompiledSchema {
            root: 0,
            plan: vec![
                Node::Record(vec![("a".into(), 1), ("b".into(), 2)]),
                Node::Union(vec![3, 4]),
                Node::Enum(vec!["Reserved0".into(), "Buy".into(), "Sell".into()]),
                Node::Null,
                Node::Long,
            ],
        };
        const VALUE: Layout = Union(&[Null, Long]);
        assert!(Record(&[("a", VALUE), ("b", SIDE)]).matches(&schema));
        assert!(!Record(&[("b", SIDE), ("a", VALUE)]).matches(&schema));
        assert!(!Record(&[("a", VALUE)]).matches(&schema));
        assert!(!Record(&[("a", Union(&[Long, Null])), ("b", SIDE)]).matches(&schema));
        assert!(
            !Record(&[("a", VALUE), ("b", Enum(&["Reserved0", "Sell", "Buy"]))]).matches(&schema)
        );
    }
}
