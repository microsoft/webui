// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

use napi::bindgen_prelude::AsyncTask;
use napi::{Env, Error, Task};
use napi_derive::napi;

/// JSON output passed through N-API all at once.
#[napi(object)]
pub struct JsExternalProjection {
    /// Validated absolute manifest path.
    pub manifest_path: String,
    /// Standard serialized state-projection v1 manifest.
    pub manifest_json: String,
}

/// External graph analysis performed off the Node event loop.
pub struct ExternalProjectionTask(Option<String>);

impl Task for ExternalProjectionTask {
    type Output = JsExternalProjection;
    type JsValue = JsExternalProjection;

    fn compute(&mut self) -> napi::Result<Self::Output> {
        let json = self
            .0
            .take()
            .ok_or_else(|| Error::from_reason("External projection input was already consumed"))?;
        let proof = webui::compile_projection(&json)
            .map_err(|error| Error::from_reason(error.to_string()))?;
        let manifest_path = proof
            .manifest_path
            .into_os_string()
            .into_string()
            .map_err(|_| Error::from_reason("External manifest path must be UTF-8"))?;
        let manifest_json = serde_json::to_string(&proof.manifest)
            .map_err(|error| Error::from_reason(error.to_string()))?;
        Ok(JsExternalProjection {
            manifest_path,
            manifest_json,
        })
    }

    fn resolve(&mut self, _: Env, output: Self::Output) -> napi::Result<Self::JsValue> {
        Ok(output)
    }
}

/// Compile projection from an external bundler's resolved graph and hashes.
#[napi(js_name = "compileProjection")]
pub fn compile_projection(graph_json: String) -> AsyncTask<ExternalProjectionTask> {
    AsyncTask::new(ExternalProjectionTask(Some(graph_json)))
}
