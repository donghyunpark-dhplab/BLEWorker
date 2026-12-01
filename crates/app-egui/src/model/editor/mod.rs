//! Pure logic shared by the editors (Macros, Definitions, and later Peripheral): validation
//! issues, draft editing with dirty state, UUID / HEX / byte-pattern text input and untrusted
//! JSON helpers, plus the HEX helpers the models share. The widgets are in
//! `crate::widgets::editor`.

pub mod byte_pattern;
pub mod draft;
pub mod hex_input;
pub mod issues;
pub mod json;
pub mod uuid_input;
