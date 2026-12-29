//! Compatibility layer: the pure Office block editing logic now lives in
//! `harness_workspace::documents::office`.
pub(super) use harness_workspace::documents::office::{Block, Edit, process};
