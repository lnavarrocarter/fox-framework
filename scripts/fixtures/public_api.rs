//! Public metadata fixture, compiled with nightly-2026-11-30.
#![crate_name = "website_fixture"]

mod hidden {
    /// A publicly reexported structure.
    pub struct Renamed {
        /// A visible field.
        pub code: u16,
        secret: bool,
    }

    impl Renamed {
        /// Build a value.
        pub fn new(code: u16) -> Self {
            Self { code, secret: false }
        }

        fn private_method(&self) {}
    }

    /// An implementation detail.
    pub struct NeverPublished;
}

pub use hidden::Renamed as Exported;
pub use std::path::PathBuf;

/// Hidden implementation detail.
#[doc(hidden)]
pub struct HiddenFromDocs;

/// A public declarative macro.
#[macro_export]
macro_rules! answer {
    () => {
        42
    };
}

/// Public module documentation.
pub mod nested {
    /// A generic result.
    pub enum Outcome<T> {
        /// Success.
        Ready(T),
        /// Failure.
        Error {
            /// Error code.
            code: u16,
        },
    }

    /// A rendering contract.
    pub trait Render {
        /// Output type.
        type Output;
        /// Default limit.
        const LIMIT: usize = 4;
        /// Render a borrowed value.
        fn render(&self, label: &str) -> Self::Output;
    }

    /// Borrowed generic alias.
    pub type Borrowed<'a, T> = &'a [T];
    /// A public constant.
    pub const LIMIT: usize = 8;
    /// A public function.
    pub fn compute<T: Clone>(input: &T) -> Option<T> {
        Some(input.clone())
    }

    /// Higher-ranked callback with a slice and a function pointer.
    pub fn callback(cb: for<'a> fn(&'a str) -> &'a str) -> [u8; 2] {
        let _ = cb;
        [0; 2]
    }

    /// Opaque input and output types.
    pub fn opaque(value: impl AsRef<str>) -> impl Iterator<Item = usize> {
        [value.as_ref().len()].into_iter()
    }

    /// Public union.
    pub union Bits {
        /// Integer representation.
        pub number: u32,
        /// Floating point representation.
        pub float: f32,
    }
}
