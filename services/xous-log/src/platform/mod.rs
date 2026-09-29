#[cfg(any(feature = "precursor", feature = "renode"))]
#[macro_use]
pub mod precursor;

#[cfg(any(feature = "precursor", feature = "renode"))]
pub use precursor::debug;
#[cfg(any(feature = "precursor", feature = "renode"))]
pub use precursor::implementation;

#[cfg(not(target_os = "xous"))]
#[macro_use]
pub mod hosted;

#[cfg(not(target_os = "xous"))]
pub use hosted::implementation;

#[cfg(any(feature = "atsama5d27"))]
#[macro_use]
pub mod atsama5d2;

#[cfg(feature = "atsama5d27")]
pub use atsama5d2::console;
#[cfg(feature = "atsama5d27")]
pub use atsama5d2::debug;
#[cfg(feature = "atsama5d27")]
pub use atsama5d2::implementation;

#[cfg(any(feature = "bao1x"))]
#[macro_use]
pub mod bao1x;

#[cfg(any(feature = "bao1x"))]
pub use bao1x::debug;
#[cfg(any(feature = "bao1x"))]
pub use bao1x::implementation;

#[cfg(any(feature = "esp32s31"))]
#[macro_use]
pub mod esp32s31;

#[cfg(any(feature = "esp32s31"))]
pub use esp32s31::debug;
#[cfg(any(feature = "esp32s31"))]
pub use esp32s31::implementation;
