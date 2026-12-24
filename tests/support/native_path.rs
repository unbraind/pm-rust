//! Native path values for testing exact recovery without filesystem constraints.

use std::ffi::OsString;

/// Returns a single path component with no lossless UTF-8 representation.
#[cfg(unix)]
pub(crate) fn non_utf8_component() -> OsString {
    use std::os::unix::ffi::OsStringExt as _;
    OsString::from_vec(b"selected-\xff".to_vec())
}

/// Returns a single path component containing an unpaired UTF-16 surrogate.
#[cfg(windows)]
pub(crate) fn non_utf8_component() -> OsString {
    use std::os::windows::ffi::OsStringExt as _;
    let mut name = OsString::from("selected-");
    name.push(OsString::from_wide(&[0xD800]));
    name
}
