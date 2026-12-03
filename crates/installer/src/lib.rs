//! Building blocks of the setup program. They live in a library so they can be tested without
//! the administrator rights the executable itself demands.

#![cfg(windows)]

pub mod cli;
pub mod engine;
pub mod lang;
pub mod system;
pub mod ui;
