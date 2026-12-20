// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Workspace-excluded Rust verification suite (`proptest`, Stateright,
//! cross-engine differential oracles, and fuzz corpus replay).
//!
//! Kept outside the root Cargo workspace so `Cargo.lock` and published/vendored
//! `crates/webui-*` manifests stay completely free of verification-only crates.
