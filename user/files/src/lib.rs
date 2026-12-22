//! The part of each file store that never talks to a disk or a client, so
//! that it can be tested on the host.
#![no_std]

#[cfg(test)]
extern crate std;

pub mod treefs;
