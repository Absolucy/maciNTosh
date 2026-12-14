// SPDX-License-Identifier: GPL-2.0-only
//! Screens, keyboard handling and software drawing shared by arcpart.exe
//! and the Linux harness. Draws into a plain pixel buffer; getting pixels
//! onto real hardware is the caller's job.

#![no_std]

pub mod font;
pub mod framebuffer;
pub mod key;
pub mod surface;
mod testcard;
pub mod text;
pub mod theme;
pub mod viewer;
