//! The subset of BCS that Sui Move events and objects use.
//!
//! Move events arrive as BCS: fixed-width little-endian integers, `Option` as
//! a one-byte tag, and vectors behind a ULEB128 length. The layouts are small
//! and fixed, so a cursor is enough.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The payload ended before the field at this offset.
    Truncated { offset: usize, needed: usize },
    /// An `Option` or `bool` tag that is neither 0 nor 1.
    InvalidTag { offset: usize, tag: u8 },
    /// A vector length that does not fit, or is not canonical ULEB128.
    InvalidLength { offset: usize },
    /// Bytes left over after the last field: the layout has changed.
    TrailingBytes { remaining: usize },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { offset, needed } => {
                write!(f, "payload ends at byte {offset}, {needed} more needed")
            }
            Self::InvalidTag { offset, tag } => write!(f, "invalid tag {tag} at byte {offset}"),
            Self::InvalidLength { offset } => write!(f, "invalid vector length at byte {offset}"),
            Self::TrailingBytes { remaining } => {
                write!(f, "{remaining} bytes follow the last field")
            }
        }
    }
}

impl std::error::Error for DecodeError {}

pub struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let end = self.offset + N;
        let Some(slice) = self.bytes.get(self.offset..end) else {
            return Err(DecodeError::Truncated {
                offset: self.offset,
                needed: end - self.bytes.len(),
            });
        };
        self.offset = end;
        Ok(slice.try_into().expect("slice has length N"))
    }

    pub fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take::<1>()?[0])
    }

    pub fn bool(&mut self) -> Result<bool, DecodeError> {
        let offset = self.offset;
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            tag => Err(DecodeError::InvalidTag { offset, tag }),
        }
    }

    pub fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.take()?))
    }

    pub fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.take()?))
    }

    pub fn u128(&mut self) -> Result<u128, DecodeError> {
        Ok(u128::from_le_bytes(self.take()?))
    }

    /// A `u256`, or a 32-byte object ID, as its bytes in wire order.
    pub fn bytes32(&mut self) -> Result<[u8; 32], DecodeError> {
        self.take()
    }

    pub fn option<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<T, DecodeError>,
    ) -> Result<Option<T>, DecodeError> {
        Ok(if self.bool()? {
            Some(read(self)?)
        } else {
            None
        })
    }

    pub fn vector<T>(
        &mut self,
        mut read: impl FnMut(&mut Self) -> Result<T, DecodeError>,
    ) -> Result<Vec<T>, DecodeError> {
        let len = self.uleb128_len()?;
        // An element is at least one byte, so a length past the payload is a
        // corrupt length rather than a reason to allocate.
        if len > self.bytes.len() - self.offset {
            return Err(DecodeError::InvalidLength {
                offset: self.offset,
            });
        }
        (0..len).map(|_| read(self)).collect()
    }

    fn uleb128_len(&mut self) -> Result<usize, DecodeError> {
        let start = self.offset;
        let mut value: u64 = 0;
        for shift in (0..32).step_by(7) {
            let byte = self.u8()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                // BCS lengths are canonical: no padding zero groups.
                if byte == 0 && shift > 0 {
                    break;
                }
                return usize::try_from(value)
                    .ok()
                    .filter(|len| *len <= u32::MAX as usize)
                    .ok_or(DecodeError::InvalidLength { offset: start });
            }
        }
        Err(DecodeError::InvalidLength { offset: start })
    }

    pub fn finish(self) -> Result<(), DecodeError> {
        match self.bytes.len() - self.offset {
            0 => Ok(()),
            remaining => Err(DecodeError::TrailingBytes { remaining }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_integers_little_endian() {
        let mut reader = Reader::new(&[1, 2, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(reader.u8(), Ok(1));
        assert_eq!(reader.u32(), Ok(2));
        assert_eq!(reader.u64(), Ok(3));
        assert_eq!(reader.finish(), Ok(()));
    }

    #[test]
    fn option_reads_its_tag() {
        let mut reader = Reader::new(&[0, 1, 7]);
        assert_eq!(reader.option(Reader::u8), Ok(None));
        assert_eq!(reader.option(Reader::u8), Ok(Some(7)));
        assert_eq!(
            Reader::new(&[2]).option(Reader::u8),
            Err(DecodeError::InvalidTag { offset: 0, tag: 2 })
        );
    }

    #[test]
    fn vector_reads_a_uleb128_length() {
        let mut bytes = vec![0x80, 0x01];
        bytes.extend(std::iter::repeat_n(9, 128));
        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.vector(Reader::u8).map(|v| v.len()), Ok(128));
        assert_eq!(reader.finish(), Ok(()));
    }

    #[test]
    fn rejects_truncation_overlong_lengths_and_leftovers() {
        assert_eq!(
            Reader::new(&[1, 2, 3]).u64(),
            Err(DecodeError::Truncated {
                offset: 0,
                needed: 5
            })
        );
        // Claims 5 elements with 1 byte left.
        assert_eq!(
            Reader::new(&[5, 0]).vector(Reader::u8),
            Err(DecodeError::InvalidLength { offset: 1 })
        );
        // 0x80 0x00 is a padded encoding of zero.
        assert_eq!(
            Reader::new(&[0x80, 0x00]).vector(Reader::u8),
            Err(DecodeError::InvalidLength { offset: 0 })
        );
        let mut reader = Reader::new(&[1, 2]);
        reader.u8().unwrap();
        assert_eq!(
            reader.finish(),
            Err(DecodeError::TrailingBytes { remaining: 1 })
        );
    }
}
