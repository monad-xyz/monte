//! Segments decoded once and kept across the windows of a continuous replay.
//!
//! A windowed replay reads every segment a window overlaps and keeps the
//! records whose own timestamp falls in the window: archives are not sorted, so
//! a record's place in the file says nothing about which window it belongs to.
//! Reading a fifteen-minute segment afresh for each one-minute window decoded
//! it fifteen times. A continuous replay instead keeps each segment's decoded
//! rows until its windows have moved past it. Every window still sees all of a
//! segment's rows, in file order, exactly as a fresh read gives them, so what a
//! window keeps does not change.
use crate::avro_decode::read_rows;
use anyhow::{Result, anyhow};
use serde::de::DeserializeOwned;
use std::{
    any::Any,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(crate) struct Segments {
    /// Whether rows outlive the read that decoded them.
    keep: bool,
    segments: Vec<Segment>,
}

struct Segment {
    path: PathBuf,
    /// A segment rewritten since it was decoded is decoded again.
    version: (u64, Option<SystemTime>),
    rows: Box<dyn Any + Send>,
}

impl Default for Segments {
    fn default() -> Self {
        Self::kept()
    }
}

impl Segments {
    /// Keep each segment's rows for later windows, until [`Segments::retain`]
    /// drops it.
    pub(crate) fn kept() -> Self {
        Self {
            keep: true,
            segments: Vec::new(),
        }
    }

    /// Decode each segment for the one read that asks for it, holding no more
    /// than one segment's rows at a time.
    pub(crate) fn transient() -> Self {
        Self {
            keep: false,
            segments: Vec::new(),
        }
    }

    /// Forget every segment not in `paths`, the segments the current window
    /// overlaps: windows only move forward, so none of the others is read again.
    pub(crate) fn retain(&mut self, paths: &[PathBuf]) {
        self.segments
            .retain(|segment| paths.contains(&segment.path));
    }

    /// Every record in `path` as a `T`, in file order.
    pub(crate) fn rows<T: DeserializeOwned + Send + 'static>(
        &mut self,
        path: &Path,
    ) -> Result<&[T]> {
        self.rows_as(path, |row: T| Ok(row))
    }

    /// Every record in `path` decoded as a `T` and converted by `convert`, in
    /// file order. Conversion runs once per segment, like decoding.
    pub(crate) fn rows_as<T: DeserializeOwned, U: Send + 'static>(
        &mut self,
        path: &Path,
        mut convert: impl FnMut(T) -> Result<U>,
    ) -> Result<&[U]> {
        let metadata = fs::metadata(path)
            .map_err(|error| anyhow!("failed to open {}: {error}", path.display()))?;
        let version = (metadata.len(), metadata.modified().ok());
        let cached = self.segments.iter().position(|segment| {
            segment.path == path && segment.version == version && segment.rows.is::<Vec<U>>()
        });
        let index = match cached {
            Some(index) => index,
            None => {
                if !self.keep {
                    self.segments.clear();
                }
                self.segments.retain(|segment| segment.path != path);
                let mut rows = Vec::new();
                read_rows(path, |row: T| {
                    rows.push(convert(row)?);
                    Ok(())
                })?;
                self.segments.push(Segment {
                    path: path.to_path_buf(),
                    version,
                    rows: Box::new(rows),
                });
                self.segments.len() - 1
            }
        };
        Ok(self.segments[index]
            .rows
            .downcast_ref::<Vec<U>>()
            .expect("checked or just decoded as Vec<U>"))
    }

    /// Every record in `path` as a `T`, decoded with a schema-compiled fast
    /// path when `compile` recognizes the file's schema, or falling back to
    /// `serde` otherwise. Cached once per segment like [`Self::rows`].
    pub(crate) fn rows_with<T: DeserializeOwned + Send + 'static, P>(
        &mut self,
        path: &Path,
        compile: impl FnOnce(&crate::avro_decode::CompiledSchema) -> Option<P>,
        decode: impl FnMut(
            &P,
            &crate::avro_decode::CompiledSchema,
            &mut &[u8],
        ) -> crate::avro_decode::DecodeResult<T>,
    ) -> Result<&[T]> {
        let metadata = fs::metadata(path)
            .map_err(|error| anyhow!("failed to open {}: {error}", path.display()))?;
        let version = (metadata.len(), metadata.modified().ok());
        let cached = self.segments.iter().position(|segment| {
            segment.path == path && segment.version == version && segment.rows.is::<Vec<T>>()
        });
        let index = match cached {
            Some(index) => index,
            None => {
                if !self.keep {
                    self.segments.clear();
                }
                self.segments.retain(|segment| segment.path != path);
                let mut rows = Vec::new();
                crate::avro_decode::read_rows_with(path, compile, decode, |row: T| {
                    rows.push(row);
                    Ok(())
                })?;
                self.segments.push(Segment {
                    path: path.to_path_buf(),
                    version,
                    rows: Box::new(rows),
                });
                self.segments.len() - 1
            }
        };
        Ok(self.segments[index]
            .rows
            .downcast_ref::<Vec<T>>()
            .expect("checked or just decoded as Vec<T>"))
    }
}

#[cfg(test)]
#[path = "segments_tests.rs"]
mod tests;
