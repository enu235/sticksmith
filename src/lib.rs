//! Sticksmith: raw-write disk images to USB drives on Windows.

#[cfg(not(windows))]
compile_error!("Sticksmith only supports Windows");

pub mod copy;
pub mod plan;
pub mod sha256;
#[cfg(windows)]
pub mod win;
#[cfg(windows)]
pub mod filecopy;
#[cfg(windows)]
pub mod writer;
