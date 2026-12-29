//! Measures how well threadgrep finds a conversation that somebody half
//! remembers. `docs/evals.md` explains the numbers.
#![forbid(unsafe_code)]

pub mod corpus;
pub mod filler;
mod fixture;
pub mod floor;
pub mod hard;
mod long_work;
pub mod measure;
pub mod perf;
pub mod prng;
pub mod rules;
pub mod topics;
