use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{self, ErrorKind, Read, Write};

pub(super) const MAX_FRAME: usize = 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub(crate) struct RequestFrame {
    pub(super) id: u64,
    #[serde(flatten)]
    pub(super) request: BridgeRequest,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub(super) enum BridgeRequest {
    Ping {
        echo: String,
    },
    ListTabs,
    ReadSelection {
        tab_id: Option<i32>,
    },
    ReplaceSelection {
        tab_id: i32,
        receipt: String,
        text: String,
    },
    Click {
        tab_id: Option<i32>,
        selector: String,
    },
    Scroll {
        tab_id: Option<i32>,
        selector: Option<String>,
        dy: i32,
    },
    Probe {
        tab_id: Option<i32>,
    },
    InspectPoints {
        tab_id: Option<i32>,
        points: Vec<InspectPoint>,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct InspectPoint {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) point_id: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) x: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) y: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rx: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ry: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct InspectedElement {
    pub(crate) selector: String,
    pub(crate) tag: String,
    #[serde(default)]
    pub(crate) text: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct InspectedHit {
    pub(crate) point_id: u16,
    pub(crate) hit: Option<InspectedElement>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct ResponseFrame {
    pub(super) id: u64,
    #[serde(flatten)]
    pub(super) reply: BridgeReply,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(test, derive(Debug))]
#[serde(rename_all = "snake_case")]
pub(crate) enum BridgeStatus {
    Verified,
    Unverifiable,
    Conflict,
    Unavailable,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct BridgeReply {
    pub(crate) status: BridgeStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tab_id: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) selection: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) receipt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) method: Option<EditMethod>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) before: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) after: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tabs: Option<Vec<BrowserTab>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pong: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) document_nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) viewport_seq: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) caps: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) hits: Option<Vec<InspectedHit>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) site_rev: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) elements: Option<Vec<InspectedElement>>,
}

impl BridgeReply {
    pub(super) fn status(status: BridgeStatus, reason: Option<&str>) -> Self {
        Self {
            status,
            tab_id: None,
            title: None,
            url: None,
            selection: None,
            receipt: None,
            method: None,
            before: None,
            after: None,
            tabs: None,
            reason: reason.map(String::from),
            pong: None,
            document_nonce: None,
            viewport_seq: None,
            caps: None,
            hits: None,
            site_rev: None,
            elements: None,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum EditMethod {
    ExecCommand,
    Fallback,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct BrowserTab {
    pub(crate) tab_id: i32,
    pub(crate) title: Option<String>,
    pub(crate) url: Option<String>,
    pub(crate) active: bool,
}

pub(super) enum FrameRead {
    Pending,
    End,
    Frame(Vec<u8>),
}

#[derive(Default)]
pub(super) struct FrameReader {
    header: [u8; 4],
    header_len: usize,
    body: Vec<u8>,
    body_len: usize,
}

impl FrameReader {
    /// Reads at most once so the host can check both inputs between partial frames.
    pub(super) fn advance(&mut self, input: &mut impl Read) -> io::Result<FrameRead> {
        if self.header_len < self.header.len() {
            let count = read(input, &mut self.header[self.header_len..])?;
            if count == 0 && self.header_len == 0 {
                return Ok(FrameRead::End);
            }
            self.header_len += nonzero_read(count)?;
            if self.header_len == self.header.len() {
                self.body
                    .resize(checked_length(u32::from_ne_bytes(self.header) as usize)?, 0);
            }
            return Ok(FrameRead::Pending);
        }

        let count = read(input, &mut self.body[self.body_len..])?;
        self.body_len += nonzero_read(count)?;
        if self.body_len < self.body.len() {
            return Ok(FrameRead::Pending);
        }
        self.header_len = 0;
        self.body_len = 0;
        Ok(FrameRead::Frame(std::mem::take(&mut self.body)))
    }

    pub(super) fn receive<T: DeserializeOwned>(
        &mut self,
        mut input: impl Read,
    ) -> io::Result<Option<T>> {
        loop {
            match self.advance(&mut input)? {
                FrameRead::Pending => {}
                FrameRead::End => return Ok(None),
                FrameRead::Frame(body) => return decode(&body).map(Some),
            }
        }
    }
}

fn read(input: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        match input.read(buffer) {
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

fn nonzero_read(count: usize) -> io::Result<usize> {
    if count == 0 {
        return Err(io::Error::new(
            ErrorKind::UnexpectedEof,
            "truncated Chrome bridge frame",
        ));
    }
    Ok(count)
}

fn checked_length(size: usize) -> io::Result<usize> {
    if !(1..=MAX_FRAME).contains(&size) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "invalid Chrome bridge frame length",
        ));
    }
    Ok(size)
}

pub(super) fn decode<T: DeserializeOwned>(body: &[u8]) -> io::Result<T> {
    // Serde errors can include the original contents. Keep them off stderr.
    let invalid = || io::Error::new(ErrorKind::InvalidData, "invalid Chrome bridge message");
    let json = std::str::from_utf8(body).map_err(|_| invalid())?;
    serde_json::from_str(json).map_err(|_| invalid())
}

pub(super) fn encode<T: Serialize>(message: &T) -> io::Result<Vec<u8>> {
    let body = serde_json::to_vec(message)
        .map_err(|_| io::Error::new(ErrorKind::InvalidData, "invalid Chrome bridge message"))?;
    checked_length(body.len())?;
    Ok(body)
}

pub(super) fn write_frame(mut output: impl Write, body: &[u8]) -> io::Result<()> {
    let size = checked_length(body.len())? as u32;
    output.write_all(&size.to_ne_bytes())?;
    output.write_all(body)?;
    output.flush()
}
