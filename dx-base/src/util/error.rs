#[macro_export]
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

pub use crate::impl_error;
