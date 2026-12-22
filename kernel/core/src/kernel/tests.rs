//! The kernel on simulated CPUs.
//!
//! `machine` plays the hardware, including translations that stay cached
//! until the kernel asks for them to go. `audit` recomputes every count,
//! list and mapping from scratch and compares. `calls` checks one behaviour
//! at a time, and `turns` who gets the CPU. `random` lets several CPUs do
//! whatever a program could, with an audit after every event.

mod audit;
mod calls;
mod machine;
mod random;
mod turns;
