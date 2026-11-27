//! Embedded terminal for agent tabs: a PTY session backed by `alacritty_terminal` and a GPUI
//! view that renders it with keyboard, IME and clipboard input.

pub mod colors;
pub mod pty;
pub mod view;
