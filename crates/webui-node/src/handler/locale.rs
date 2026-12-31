// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use std::sync::Arc;

use napi::bindgen_prelude::ObjectFinalize;
use napi::{Env, Error, Task};
use napi_derive::napi;

use super::{invalid_utf8_error, HandlerLocalePack, HandlerProtocol};

/// Immutable server locale data created by `Protocol.prepareLocalePack()`.
#[napi(custom_finalize)]
pub struct PreparedLocalePack {
    pub(super) pack: HandlerLocalePack,
    size_hint: i64,
}

impl PreparedLocalePack {
    pub(super) fn new(env: Env, pack: HandlerLocalePack) -> napi::Result<Self> {
        let size_hint = i64::try_from(pack.heap_bytes()).unwrap_or(i64::MAX);
        env.adjust_external_memory(size_hint)?;
        Ok(Self { pack, size_hint })
    }
}

impl ObjectFinalize for PreparedLocalePack {
    fn finalize(self, env: Env) -> napi::Result<()> {
        env.adjust_external_memory(-self.size_hint)?;
        Ok(())
    }
}

/// Native work queued by `Protocol.prepareLocalePackAsync()`.
pub struct PrepareLocalePackTask {
    pub(super) protocol: Arc<HandlerProtocol>,
    pub(super) bytes: Vec<u8>,
}

impl Task for PrepareLocalePackTask {
    type Output = HandlerLocalePack;
    type JsValue = PreparedLocalePack;

    fn compute(&mut self) -> napi::Result<Self::Output> {
        let bytes = std::mem::take(&mut self.bytes);
        let json = std::str::from_utf8(&bytes).map_err(invalid_utf8_error)?;
        self.protocol
            .prepare_locale_pack(json)
            .map_err(|error| Error::from_reason(error.to_string()))
    }

    fn resolve(&mut self, env: Env, pack: Self::Output) -> napi::Result<Self::JsValue> {
        PreparedLocalePack::new(env, pack)
    }
}
