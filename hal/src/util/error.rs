//! Boilerplate for the crate's error enums.

/// Implements [`Display`](core::fmt::Display) and [`core::error::Error`] for
/// an error enum from one line of text per variant.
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
