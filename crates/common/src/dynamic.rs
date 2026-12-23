//! Runtime loading of optional native APIs.
//!
//! OHOS musl binds eagerly: a hard `extern` reference to a symbol that is
//! missing on the running device makes the dynamic linker reject the whole
//! library ("Error relocating ... symbol not found"). Symbols introduced in
//! newer API levels must therefore be resolved at runtime via `dlopen` /
//! `dlsym` (through `libloading`) instead of being linked directly.
//!
//! Symbols must be resolved against the [`Library`] handle returned by
//! [`open_library`], not `RTLD_DEFAULT`: OHOS musl places `dlopen`ed libraries
//! in the local scope, so a default-scope lookup does not see them.

use std::ffi::CStr;

pub use libloading::Library;

/// Opens a shared library by file name (e.g. `"libavplayer.so"`), returning
/// `None` if the device does not provide it.
///
/// If the library is already loaded (e.g. as a `DT_NEEDED` dependency of the
/// current binary), this only bumps its reference count. Keep the returned
/// [`Library`] alive for as long as any symbol resolved from it is in use:
/// dropping it calls `dlclose`.
pub fn open_library(name: &str) -> Option<Library> {
    // SAFETY: loading a system DSO by name; the OHOS media libraries have no
    // library-specific initialization contract that `Library::new` could
    // violate.
    unsafe { Library::new(name).ok() }
}

/// Resolves the symbol `name` from `lib`, copying it out of the `Symbol`
/// guard so the value can outlive the borrow on `lib` (fn pointers are
/// `Copy`). Returns `None` if the symbol is missing (older device).
///
/// # Safety
///
/// `T` must match the symbol's actual ABI type — for functions, the exact
/// `unsafe extern "C"` signature declared by the C header. The copied value
/// is only valid while `lib` stays loaded.
pub unsafe fn symbol<T: Copy>(lib: &Library, name: &CStr) -> Option<T> {
    // SAFETY: the caller guarantees `T` matches the symbol's type;
    // `to_bytes_with_nul` provides the NUL-terminated name `get` requires.
    unsafe { lib.get::<T>(name.to_bytes_with_nul()).ok().map(|s| *s) }
}
