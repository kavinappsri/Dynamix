//! UEFI bindings

pub mod types;
pub mod config_table;
pub mod pages;
pub mod memory_map;
pub mod file;
pub mod gop;
pub mod console;
pub mod exit;

macro_rules! impl_error {
    ($ty:ty { $($pattern:pat => $message:literal),+ $(,)? }) => {
        impl ::core::fmt::Display for $ty {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                #[allow(unused_variables)]
                match *self {
                    $($pattern => ::core::write!(f, $message)),+
                }
            }
        }

        impl ::core::error::Error for $ty {}
    };
}

pub(crate) use impl_error;