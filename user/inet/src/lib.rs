//! TCP/IP for Kest, from Ethernet up to UDP, TCP and ping.
//!
//! [`wire`] reads and writes packets, and [`host`] decides what a computer on a
//! network does with them. [`endpoints`] keeps the datagrams that have arrived
//! until a program takes them. [`tcp`] is one connection, and [`streams`] is all
//! of them. None of these makes system calls: time, frames and requests come in
//! as arguments, and frames go out through a function. So the tests can use any
//! network, also one that loses packets. [`secret`] makes numbers that others on
//! the network cannot guess. [`card`] connects them to the network driver, and
//! the program `inet` to the clients.
#![no_std]

#[cfg(test)]
extern crate std;

pub mod card;
pub mod endpoints;
pub mod host;
pub mod secret;
pub mod streams;
pub mod tcp;
pub mod wire;
