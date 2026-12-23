//! TCP/IP for Kest, so far from Ethernet up to UDP and ping.
//!
//! [`wire`] reads and writes packets, [`host`] decides what a computer on a
//! network does with them, and [`endpoints`] keeps what has arrived until a
//! program takes it. None of them makes system calls: time, frames and requests
//! come in as arguments, and frames go out through a function. So the tests can
//! use any network, also one that loses packets. [`secret`] makes numbers that
//! others on the network cannot guess. [`card`] connects them to the
//! network driver, and the program `inet` to the clients.
#![no_std]

#[cfg(test)]
extern crate std;

pub mod card;
pub mod endpoints;
pub mod host;
pub mod secret;
pub mod wire;
