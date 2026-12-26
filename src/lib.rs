//! `crmg`: people from outside, as JSContact cards (RFC 9555 maps vCard to them): vCard files and any
//! CardDAV server. It only reads; the HTTP client refuses every method that could write.

pub mod carddav;
mod vcard;

pub use vcard::{
    Found, Lost, MAX_CARD_BYTES, MAX_CARD_LINES, Read, Report, decoded, for_each_card, vcards,
};
