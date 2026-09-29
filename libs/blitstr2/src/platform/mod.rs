// note: bao1x is a bit of a misplaced feature as it is a chip not a platform,
// but it's included here to make vscode code analyzer a bit happier
#[cfg(any(feature = "board-baosec", feature = "hosted-baosec"))]
mod baosec;
#[cfg(any(feature = "board-baosec", feature = "hosted-baosec"))]
pub use baosec::*;

#[cfg(any(feature = "hosted", feature = "renode", feature = "precursor"))]
mod precursor;
#[cfg(any(feature = "hosted", feature = "renode", feature = "precursor"))]
pub use precursor::*;

#[cfg(feature = "esp32s31")]
mod esp32s31;
#[cfg(feature = "esp32s31")]
pub use esp32s31::*;

// Dummy configuration to allow cargo doc to run - this has no board specified
#[cfg(any(
    all(
        not(any(feature = "board-baosec", feature = "hosted-baosec")),
        not(any(feature = "hosted", feature = "renode", feature = "precursor")),
        not(feature = "esp32s31")
    ),
    doc
))]
mod doc;

#[cfg(any(
    all(
        not(any(feature = "board-baosec", feature = "hosted-baosec")),
        not(any(feature = "hosted", feature = "renode", feature = "precursor")),
        not(feature = "esp32s31")
    ),
    doc
))]
pub use doc::*;
