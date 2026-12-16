//! Bounded sender-provided inert fields, never raw URI or thumbnail data.
use std::io::{self, Read, Write};

use super::{array, bytes, invalid, write_bytes};

// Keep parser/validator rules identical in SQLite and the companion pipe.
use super::link_preview_lexical::{
    HOST_LIMIT, SUMMARY_LIMIT, TITLE_LIMIT, body_has_host, host_valid, phrase_valid,
};

#[derive(Clone)]
pub(crate) struct LinkPreview {
    pub(crate) host: String,
    pub(crate) title: String,
    pub(crate) summary: Option<String>,
}
impl LinkPreview {
    fn valid(&self) -> bool {
        host_valid(&self.host)
            && phrase_valid(&self.title, TITLE_LIMIT)
            && self
                .summary
                .as_deref()
                .is_none_or(|text| phrase_valid(text, SUMMARY_LIMIT))
    }

    pub(crate) fn belongs_to(&self, body: &str) -> bool {
        self.valid() && body_has_host(body, &self.host)
    }

    pub(super) fn charge(&self) -> usize {
        6 + self.host.len() + self.title.len() + self.summary.as_ref().map_or(0, String::len)
    }

    pub(super) fn read(input: &mut impl Read, budget: &mut usize) -> io::Result<Option<Self>> {
        match array::<1>(input)?[0] {
            0 => Ok(None),
            1 => {
                *budget = budget.checked_sub(6).ok_or_else(invalid)?;
                let host = String::from_utf8(bytes(input, 1, HOST_LIMIT, budget)?)
                    .map_err(|_| invalid())?;
                let title = String::from_utf8(bytes(input, 1, TITLE_LIMIT, budget)?)
                    .map_err(|_| invalid())?;
                let summary = String::from_utf8(bytes(input, 0, SUMMARY_LIMIT, budget)?)
                    .map_err(|_| invalid())?;
                let preview = Self {
                    host,
                    title,
                    summary: (!summary.is_empty()).then_some(summary),
                };
                preview.valid().then_some(Some(preview)).ok_or_else(invalid)
            }
            _ => Err(invalid()),
        }
    }

    pub(super) fn write(value: Option<&Self>, out: &mut impl Write) -> io::Result<()> {
        let Some(preview) = value else {
            return out.write_all(&[0]);
        };
        if !preview.valid() {
            return Err(invalid());
        }
        out.write_all(&[1])?;
        write_bytes(out, preview.host.as_bytes())?;
        write_bytes(out, preview.title.as_bytes())?;
        write_bytes(
            out,
            preview.summary.as_deref().unwrap_or_default().as_bytes(),
        )
    }
}
