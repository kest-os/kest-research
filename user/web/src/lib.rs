//! Fetches pages from web servers.
//!
//! [`http`] writes the request and reads the answer, and [`text`] makes a page
//! safe to print. Neither makes a system call, so the tests can use any answer.
#![no_std]

#[cfg(test)]
extern crate std;

pub mod http;
pub mod text;
