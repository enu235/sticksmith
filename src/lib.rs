//! Sticksmith: raw-write disk images to USB drives on Windows.

#[cfg(not(windows))]
compile_error!("Sticksmith only supports Windows");

pub mod copy;
#[cfg(windows)]
pub mod win;
#[cfg(windows)]
pub mod writer;
