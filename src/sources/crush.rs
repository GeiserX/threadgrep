//! Crush.

use super::{Adapter, Ask, Unit};
use crate::context::{Ctx, Env};
use crate::model::Conversation;
use std::path::PathBuf;

pub struct Crush;

const ID: &str = "crush";

impl Adapter for Crush {
    fn id(&self) -> &str {
        ID
    }

    fn label(&self) -> &str {
        "Crush"
    }

    fn default_roots(&self, _env: &Env) -> Vec<PathBuf> {
        vec![]
    }

    fn files(&self) -> Vec<String> {
        vec![]
    }

    fn read(&self, _unit: &Unit, _ask: &Ask, _ctx: &Ctx, _sink: &mut dyn FnMut(Conversation)) {}
}
