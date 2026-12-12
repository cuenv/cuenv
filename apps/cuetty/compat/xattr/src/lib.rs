//! Adapter for the xattr 0.2 API used by GPUI 0.2.
//!
//! GPUI's tar reader calls `xattr::set` and nothing else. xattr 0.2.3 names
//! `libc::ENOATTR`, which libc 0.2.190 removed on Linux, so it no longer builds
//! there. xattr 1.x supplies the same function without the constant.

#![forbid(unsafe_code)]

pub use xattr_upstream::set;
