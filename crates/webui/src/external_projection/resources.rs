// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use super::{invalid, Error};

pub(super) fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, Error> {
    let read_error = |source| Error::Read {
        path: path.to_owned(),
        source,
    };
    let file = File::open(path).map_err(read_error)?;
    let metadata = file.metadata().map_err(read_error)?;
    let size = usize::try_from(metadata.len()).map_err(|_| oversized(path, limit))?;
    if !metadata.is_file() || size > limit {
        return Err(oversized(path, limit));
    }
    let mut bytes = Vec::with_capacity(size);
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() > limit {
        return Err(oversized(path, limit));
    }
    Ok(bytes)
}

#[cold]
#[inline(never)]
fn oversized(path: &Path, limit: usize) -> Error {
    invalid(format!(
        "input {} must be a regular file no larger than {limit} bytes",
        path.display()
    ))
}
