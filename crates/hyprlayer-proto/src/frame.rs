//! Two planes on one connection, split by a one-byte tag: a control frame is
//! one JSON line, a data frame a `u32` little-endian length then the payload.
//! A part frame carries a slice of a larger frame, so smaller ones can go
//! between its slices. Pure bytes in, frames out; the async I/O lives beside
//! the socket.

pub const TAG_CONTROL: u8 = b'C';
pub const TAG_DATA: u8 = b'D';
pub const TAG_PART: u8 = b'P';

#[derive(Clone, PartialEq, Eq)]
pub enum Frame {
    /// One JSON document, without its terminating newline.
    Control(String),
    Data(Vec<u8>),
}

// A control line is a whole request or response body: print its size, not its
// contents.
impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Frame::Control(line) => write!(f, "Control({} bytes)", line.len()),
            Frame::Data(payload) => write!(f, "Data({} bytes)", payload.len()),
        }
    }
}

pub fn encode(frame: &Frame) -> Vec<u8> {
    match frame {
        Frame::Control(line) => encode_control(line),
        Frame::Data(payload) => encode_data(payload),
    }
}

pub fn encode_control(line: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(line.len() + 2);
    out.push(TAG_CONTROL);
    out.extend_from_slice(line.as_bytes());
    out.push(b'\n');
    out
}

pub fn encode_data(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.push(TAG_DATA);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// One slice of a whole frame's encoding. A lane carries one frame at a time, so
/// its slices concatenate to that frame; `last` closes it. Payload: lane byte,
/// `last` byte, slice.
pub fn encode_part(lane: u8, last: bool, slice: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(slice.len() + PART_HEADER);
    out.extend_from_slice(&part_header(lane, last, slice.len()));
    out.extend_from_slice(slice);
    out
}

pub const PART_HEADER: usize = 7;

/// What a part frame carries ahead of a slice `len` bytes long.
pub fn part_header(lane: u8, last: bool, len: usize) -> [u8; PART_HEADER] {
    let [a, b, c, d] = (len as u32 + 2).to_le_bytes();
    [TAG_PART, a, b, c, d, lane, u8::from(last)]
}

/// Leads a terminal stream event that is raw output: then the output's absolute
/// offset as a `u64` little-endian, then its bytes. Other events are JSON, which
/// never starts with this byte.
pub const TAG_TERMINAL_OUTPUT: u8 = b'O';

/// A data frame carrying one client-facing stream's event: the payload is an
/// 8-byte little-endian stream id followed by the encoded event. One data
/// plane serves every open stream on the connection; this is the sub-framing
/// that tells them apart.
pub fn encode_stream_frame(stream_id: u64, event: &[u8]) -> Vec<u8> {
    encode_stream_event(stream_id, &[event])
}

/// A stream frame whose event is raw terminal output at `offset`.
pub fn encode_terminal_output_frame(stream_id: u64, offset: u64, output: &[u8]) -> Vec<u8> {
    encode_stream_event(
        stream_id,
        &[&[TAG_TERMINAL_OUTPUT], &offset.to_le_bytes(), output],
    )
}

/// What a whole stream frame carries ahead of its event: tag, length, stream id.
pub const STREAM_FRAME_HEADER: usize = 13;

/// What a raw terminal output frame carries ahead of its bytes: the stream frame's header, tag, offset.
pub const TERMINAL_OUTPUT_HEADER: usize = STREAM_FRAME_HEADER + 9;

/// A raw terminal output event's offset and bytes; `None` for any other event.
pub fn decode_terminal_output(event: &[u8]) -> Option<(u64, &[u8])> {
    let [TAG_TERMINAL_OUTPUT, rest @ ..] = event else {
        return None;
    };
    let (offset, output) = rest.split_first_chunk::<8>()?;
    Some((u64::from_le_bytes(*offset), output))
}

/// Leads a terminal stream event that is a frame of the server's screen (`SCREEN_FRAMES`): then
/// its sequence number and the history count a reattach resumes from after it, each a `u64`
/// little-endian, then the ANSI that brings the client's screen to the server's.
pub const TAG_TERMINAL_FRAME: u8 = b'F';

pub fn encode_terminal_frame(stream_id: u64, seq: u64, history: u64, bytes: &[u8]) -> Vec<u8> {
    encode_stream_event(
        stream_id,
        &[
            &[TAG_TERMINAL_FRAME],
            &seq.to_le_bytes(),
            &history.to_le_bytes(),
            bytes,
        ],
    )
}

/// A screen frame's sequence number, history count and bytes; `None` for any other event.
pub fn decode_terminal_frame(event: &[u8]) -> Option<(u64, u64, &[u8])> {
    let [TAG_TERMINAL_FRAME, rest @ ..] = event else {
        return None;
    };
    let (seq, rest) = rest.split_first_chunk::<8>()?;
    let (history, bytes) = rest.split_first_chunk::<8>()?;
    Some((
        u64::from_le_bytes(*seq),
        u64::from_le_bytes(*history),
        bytes,
    ))
}

// One allocation for the whole frame, however many pieces the event comes in.
fn encode_stream_event(stream_id: u64, event: &[&[u8]]) -> Vec<u8> {
    let len = 8 + event.iter().map(|piece| piece.len()).sum::<usize>();
    let mut out = Vec::with_capacity(5 + len);
    out.push(TAG_DATA);
    out.extend_from_slice(&(len as u32).to_le_bytes());
    out.extend_from_slice(&stream_id.to_le_bytes());
    for piece in event {
        out.extend_from_slice(piece);
    }
    out
}

/// Splits a data frame's payload into its stream id and the event bytes.
/// `None` for a payload too short to carry the id, which is always a bug on
/// the sending side rather than a wire condition to recover from.
pub fn decode_stream_frame(payload: &[u8]) -> Option<(u64, &[u8])> {
    let (id, rest) = payload.split_first_chunk::<8>()?;
    Some((u64::from_le_bytes(*id), rest))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    UnknownTag(u8),
    ControlNotUtf8,
    /// A lane's parts did not reassemble into exactly one control or data frame.
    BadPart,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::UnknownTag(tag) => write!(f, "unknown frame tag 0x{tag:02x}"),
            DecodeError::ControlNotUtf8 => write!(f, "control frame is not UTF-8"),
            DecodeError::BadPart => write!(f, "part frames did not reassemble into one frame"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Incremental decoder: feed bytes as they arrive, take frames as they complete.
#[derive(Debug, Default)]
pub struct Decoder {
    buf: Vec<u8>,
    start: usize,
    // Where the newline search resumes, so a partially delivered control line
    // is not rescanned from its first byte on every feed.
    scanned: usize,
    /// Each lane's frame so far, while its parts arrive.
    partial: Vec<(u8, Vec<u8>)>,
    consumed: u64,
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// True when no partial frame is buffered, so an EOF here is a clean one.
    pub fn is_empty(&self) -> bool {
        self.start == self.buf.len() && self.partial.is_empty()
    }

    /// Bytes fed but not yet taken as a frame: what arrived instead of a hello.
    pub fn unconsumed(&self) -> &[u8] {
        &self.buf[self.start..]
    }

    /// Bytes taken as whole frames or parts so far.
    pub fn consumed(&self) -> u64 {
        self.consumed
    }

    pub fn next_frame(&mut self) -> Result<Option<Frame>, DecodeError> {
        loop {
            let pending = &self.buf[self.start..];
            let Some(&tag) = pending.first() else {
                return Ok(None);
            };
            match tag {
                TAG_CONTROL => {
                    let from = self.scanned.max(1);
                    let Some(offset) = pending[from..].iter().position(|&b| b == b'\n') else {
                        self.scanned = pending.len();
                        return Ok(None);
                    };
                    let end = from + offset;
                    let line = std::str::from_utf8(&pending[1..end])
                        .map_err(|_| DecodeError::ControlNotUtf8)?
                        .to_owned();
                    self.consume(end + 1);
                    return Ok(Some(Frame::Control(line)));
                }
                TAG_DATA | TAG_PART => {
                    if pending.len() < 5 {
                        return Ok(None);
                    }
                    let len = u32::from_le_bytes([pending[1], pending[2], pending[3], pending[4]])
                        as usize;
                    if pending.len() < 5 + len {
                        return Ok(None);
                    }
                    let payload = pending[5..5 + len].to_vec();
                    self.consume(5 + len);
                    if tag == TAG_DATA {
                        return Ok(Some(Frame::Data(payload)));
                    }
                    if let Some(frame) = self.take_part(&payload)? {
                        return Ok(Some(frame));
                    }
                }
                other => return Err(DecodeError::UnknownTag(other)),
            }
        }
    }

    fn take_part(&mut self, payload: &[u8]) -> Result<Option<Frame>, DecodeError> {
        let [lane, last, slice @ ..] = payload else {
            return Err(DecodeError::BadPart);
        };
        let index = match self.partial.iter().position(|(l, _)| l == lane) {
            Some(index) => index,
            None => {
                self.partial.push((*lane, Vec::new()));
                self.partial.len() - 1
            }
        };
        self.partial[index].1.extend_from_slice(slice);
        if *last == 0 {
            return Ok(None);
        }
        let (_, whole) = self.partial.swap_remove(index);
        reassembled(whole).map(Some).ok_or(DecodeError::BadPart)
    }

    fn consume(&mut self, n: usize) {
        self.consumed += n as u64;
        self.start += n;
        self.scanned = 0;
        if self.start == self.buf.len() {
            self.buf.clear();
            self.start = 0;
        } else if self.start > self.buf.len() / 2 {
            self.buf.drain(..self.start);
            self.start = 0;
        }
    }
}

/// A lane's parts as the one frame they must be, taken in place: an upload is never copied.
fn reassembled(mut whole: Vec<u8>) -> Option<Frame> {
    match *whole.first()? {
        TAG_CONTROL if whole.iter().position(|&b| b == b'\n') == Some(whole.len() - 1) => {
            whole.pop();
            whole.remove(0);
            String::from_utf8(whole).ok().map(Frame::Control)
        }
        TAG_DATA
            if whole.len() >= 5
                && u32::from_le_bytes([whole[1], whole[2], whole[3], whole[4]]) as usize
                    == whole.len() - 5 =>
        {
            whole.drain(..5);
            Some(Frame::Data(whole))
        }
        _ => None,
    }
}
