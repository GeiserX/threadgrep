//! threadgrep finds old AI coding-agent conversations by what was said in them.
//!
//! The library exists so that the integration tests can reach the parsers. The
//! supported interface is the command line and the JSON formats in `docs/`.
#![forbid(unsafe_code)]

pub mod cli;
pub mod config;
pub mod context;
mod copies;
pub mod db;
pub mod engine;
mod entities;
pub mod exclude;
mod facts;
mod gate;
pub mod glob;
mod handles;
pub mod index;
pub mod injected;
pub mod json;
pub mod lines;
mod logins;
mod loose;
pub mod model;
mod needles;
pub mod output;
pub mod pack;
pub mod policy;
pub mod protocol;
pub mod remote;
pub mod serve;
pub mod sources;
mod squeeze;
pub mod text;
pub mod time;
