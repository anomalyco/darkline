//! The CLI's integration tests: the commands, their JSON and the policy checks.
//! Each file here was its own test binary, linked on its own; one binary links once.

mod common;
mod cli;
mod compress;
mod encrypted;
mod flow;
mod policy;
mod scan;
mod security;
