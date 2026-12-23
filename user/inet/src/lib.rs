//! TCP/IP for Kest, from Ethernet frames to UDP, TCP and ping.
//!
//! [`wire`] encodes and decodes packets. [`host`] routes them. [`endpoints`]
//! queues datagrams. [`tcp`] handles one connection and [`streams`] manages
//! the whole set. These modules take time, frames and requests as inputs
//! and send frames through a callback. Tests can simulate packet loss
//! without a network driver.
//!
//! [`secret`] supplies unpredictable numbers. [`card`] talks to the driver.
//! The `inet` program serves clients.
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
