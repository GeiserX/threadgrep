//! Goose.

use super::{Adapter, Ask, Unit};
use crate::context::{Ctx, Env};
use crate::model::Conversation;
use std::path::PathBuf;

pub struct Goose;

const ID: &str = "goose";

impl Adapter for Goose {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Goose"
    }

    fn default_roots(&self, _env: &Env) -> Vec<PathBuf> {
        vec![]
    }

    fn files(&self) -> Vec<String> {
        vec![]
    }

    fn read(&self, _unit: &Unit, _ask: &Ask, _ctx: &Ctx, _sink: &mut dyn FnMut(Conversation)) {}
}
