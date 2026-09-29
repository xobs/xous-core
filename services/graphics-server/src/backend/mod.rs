#[cfg(all(not(target_os = "xous")))]
mod minifb;
#[cfg(all(not(target_os = "xous")))]
pub use crate::backend::minifb::*;

#[cfg(any(feature = "precursor", feature = "renode"))]
mod betrusted;
#[cfg(any(feature = "precursor", feature = "renode"))]
pub use crate::backend::betrusted::*;

#[cfg(feature = "board-baosor")]
mod bao1x;
#[cfg(feature = "board-baosor")]
pub use crate::backend::bao1x::*;

#[cfg(feature = "esp32s31")]
mod esp32s31;
#[cfg(feature = "esp32s31")]
pub use crate::backend::esp32s31::*;
