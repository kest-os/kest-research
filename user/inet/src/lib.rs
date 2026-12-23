//! TCP/IP for Kest, so far from Ethernet up to ping.
//!
//! [`wire`] reads and writes packets, and [`host`] decides what a computer on
//! a network does with them. Neither makes system calls: time, frames and
//! requests come in as arguments, and frames go out through a function. So the
//! host can test them with any network, also one that loses packets. [`card`]
//! connects them to the network driver.
#![no_std]

#[cfg(test)]
extern crate std;

pub mod card;
pub mod host;
pub mod wire;
