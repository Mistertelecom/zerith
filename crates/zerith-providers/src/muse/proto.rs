//! The handful of protobuf messages Hatch speaks, encoded by hand.
//!
//! Schemas from the `FileDescriptorProto` blobs shipped in
//! manishkumar1601/muse-ai-api (MIT, `src/proto/schemas/*.binpb`), decoded
//! here once:
//!
//! ```text
//! ingress_rev_proxy.NoiseTransportFrame { optional int64 chunk_id = 1;
//!   optional uint32 chunk_index = 2; optional uint32 total_chunks = 3;
//!   optional bytes payload = 4; }          // proto3 `optional`: explicit presence
//! hatch.noise.ServiceRequest  { ServiceType service = 1; bytes payload = 2; }
//! hatch.noise.ServiceResponse { bytes payload = 1; }
//! hatch.noise.ServiceFrame    { int64 stream_id = 1; oneof kind {
//!   ApplicationRequest request = 2; ApplicationResponse response = 3;
//!   BodyChunk body_chunk = 4; Reset reset = 5; } }
//! hatch.noise.Header              { string key = 1; string value = 2; }
//! hatch.noise.ApplicationRequest  { string verb = 1; string path = 2;
//!   repeated Header headers = 3; bytes body = 4; bool end_body = 5; }
//! hatch.noise.ApplicationResponse { int32 status = 1; repeated Header headers = 2;
//!   bytes body = 3; bool end_body = 4; }
//! hatch.noise.BodyChunk { bytes data = 1; bool end_body = 2; }
//! hatch.noise.Reset     { Code code = 1; string reason = 2; }
//! ```
//!
//! Six tiny messages do not justify `prost` + a build script; the encoder
//! below writes canonical proto3 (defaults omitted, except the transport
//! frame, whose fields have explicit presence and are always written, as the
//! web client does).

/// Server limit is 65 535 bytes per frame; the web client and the reference
/// chunk at 48 KB, and the server silently drops anything larger.
pub const MAX_CHUNK_PAYLOAD: usize = 48 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    Truncated,
    BadWireType(u8),
    VarintOverflow,
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::Truncated => write!(f, "protobuf truncado"),
            ProtoError::BadWireType(w) => write!(f, "protobuf: wire type {w} inesperado"),
            ProtoError::VarintOverflow => write!(f, "protobuf: varint grande demais"),
        }
    }
}

type PResult<T> = std::result::Result<T, ProtoError>;

// --- writer -------------------------------------------------------------------

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_tag(out: &mut Vec<u8>, field: u32, wire: u8) {
    put_varint(out, (u64::from(field) << 3) | u64::from(wire));
}

fn put_bytes(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    put_tag(out, field, 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// Proto3 implicit presence: an empty string/bytes field is not written.
fn put_bytes_nonempty(out: &mut Vec<u8>, field: u32, bytes: &[u8]) {
    if !bytes.is_empty() {
        put_bytes(out, field, bytes);
    }
}

fn put_uint(out: &mut Vec<u8>, field: u32, v: u64) {
    if v != 0 {
        put_tag(out, field, 0);
        put_varint(out, v);
    }
}

// --- reader -------------------------------------------------------------------

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

enum Value<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn varint(&mut self) -> PResult<u64> {
        let mut out = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *self.buf.get(self.pos).ok_or(ProtoError::Truncated)?;
            self.pos += 1;
            out |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Ok(out);
            }
        }
        Err(ProtoError::VarintOverflow)
    }

    fn take(&mut self, n: usize) -> PResult<&'a [u8]> {
        let end = self.pos.checked_add(n).ok_or(ProtoError::Truncated)?;
        let s = self.buf.get(self.pos..end).ok_or(ProtoError::Truncated)?;
        self.pos = end;
        Ok(s)
    }

    /// Next `(field, value)`, or `None` at the end. Unknown fields are
    /// returned too, so the caller can skip them: Meta adding a field must not
    /// break the parse.
    fn next(&mut self) -> PResult<Option<(u32, Value<'a>)>> {
        if self.pos >= self.buf.len() {
            return Ok(None);
        }
        let key = self.varint()?;
        let field = (key >> 3) as u32;
        let wire = (key & 7) as u8;
        let v = match wire {
            0 => Value::Varint(self.varint()?),
            1 => {
                self.take(8)?;
                Value::Fixed
            }
            2 => {
                let len = self.varint()? as usize;
                Value::Bytes(self.take(len)?)
            }
            5 => {
                self.take(4)?;
                Value::Fixed
            }
            w => return Err(ProtoError::BadWireType(w)),
        };
        Ok(Some((field, v)))
    }
}

fn as_string(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

// --- messages -----------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransportFrame {
    pub chunk_id: i64,
    pub chunk_index: u32,
    pub total_chunks: u32,
    pub payload: Vec<u8>,
}

impl TransportFrame {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.payload.len() + 24);
        // explicit presence: always written, zero included
        put_tag(&mut out, 1, 0);
        put_varint(&mut out, self.chunk_id as u64);
        put_tag(&mut out, 2, 0);
        put_varint(&mut out, u64::from(self.chunk_index));
        put_tag(&mut out, 3, 0);
        put_varint(&mut out, u64::from(self.total_chunks));
        put_bytes(&mut out, 4, &self.payload);
        out
    }

    pub fn decode(buf: &[u8]) -> PResult<Self> {
        let mut f = TransportFrame {
            total_chunks: 1,
            ..Default::default()
        };
        let mut r = Reader::new(buf);
        while let Some((field, v)) = r.next()? {
            match (field, v) {
                (1, Value::Varint(n)) => f.chunk_id = n as i64,
                (2, Value::Varint(n)) => f.chunk_index = n as u32,
                (3, Value::Varint(n)) => f.total_chunks = n as u32,
                (4, Value::Bytes(b)) => f.payload = b.to_vec(),
                _ => {}
            }
        }
        Ok(f)
    }
}

/// Splits one serialized `ServiceRequest` into transport frames of at most
/// [`MAX_CHUNK_PAYLOAD`] bytes each, all under `chunk_id`.
pub fn chunk(chunk_id: i64, service_request: &[u8]) -> Vec<TransportFrame> {
    let total = service_request.len().div_ceil(MAX_CHUNK_PAYLOAD).max(1);
    (0..total)
        .map(|i| {
            let start = i * MAX_CHUNK_PAYLOAD;
            let end = (start + MAX_CHUNK_PAYLOAD).min(service_request.len());
            TransportFrame {
                chunk_id,
                chunk_index: i as u32,
                total_chunks: total as u32,
                payload: service_request[start..end].to_vec(),
            }
        })
        .collect()
}

/// Rebuilds messages from transport frames that may interleave. Bounded: a
/// peer that opens chunk groups and never finishes them cannot grow it past
/// [`Reassembler::MAX_OPEN`] groups.
/// One chunk group in flight: `(chunk_id, total_chunks, parts by index)`.
type OpenGroup = (i64, u32, Vec<Option<Vec<u8>>>);

#[derive(Debug, Default)]
pub struct Reassembler {
    open: Vec<OpenGroup>,
}

impl Reassembler {
    pub const MAX_OPEN: usize = 128;

    /// Feeds one frame; returns the whole payload once every chunk of its
    /// group arrived. Malformed framing (index out of range, a total that
    /// changes mid-group) drops the frame instead of corrupting the payload.
    pub fn push(&mut self, f: TransportFrame) -> Option<Vec<u8>> {
        let total = f.total_chunks.max(1);
        if f.chunk_index >= total || total > 4096 {
            return None;
        }
        if total == 1 {
            return Some(f.payload);
        }
        let idx = match self.open.iter().position(|(id, _, _)| *id == f.chunk_id) {
            Some(i) => {
                if self.open[i].1 != total {
                    return None;
                }
                i
            }
            None => {
                if self.open.len() >= Self::MAX_OPEN {
                    // oldest half out; a well-behaved server never gets here
                    self.open.drain(..Self::MAX_OPEN / 2);
                }
                self.open
                    .push((f.chunk_id, total, vec![None; total as usize]));
                self.open.len() - 1
            }
        };
        self.open[idx].2[f.chunk_index as usize] = Some(f.payload);
        if self.open[idx].2.iter().all(Option::is_some) {
            let (_, _, parts) = self.open.remove(idx);
            return Some(parts.into_iter().flatten().flatten().collect());
        }
        None
    }

    pub fn open_groups(&self) -> usize {
        self.open.len()
    }
}

pub const SERVICE_DAEMON: u64 = 0;

/// `ServiceRequest { service, payload }`. DAEMON is 0, so a well-formed one
/// starts straight at field 2 (`0x12`), like the browser's.
pub fn service_request(service: u64, service_frame: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(service_frame.len() + 8);
    put_uint(&mut out, 1, service);
    put_bytes(&mut out, 2, service_frame);
    out
}

/// `ServiceResponse.payload`.
pub fn service_response_payload(buf: &[u8]) -> PResult<Vec<u8>> {
    let mut r = Reader::new(buf);
    let mut payload = Vec::new();
    while let Some((field, v)) = r.next()? {
        if let (1, Value::Bytes(b)) = (field, v) {
            payload = b.to_vec();
        }
    }
    Ok(payload)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppRequest {
    pub verb: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub end_body: bool,
}

fn encode_header(k: &str, v: &str) -> Vec<u8> {
    let mut h = Vec::with_capacity(k.len() + v.len() + 4);
    put_bytes_nonempty(&mut h, 1, k.as_bytes());
    put_bytes_nonempty(&mut h, 2, v.as_bytes());
    h
}

fn decode_header(b: &[u8]) -> PResult<(String, String)> {
    let mut r = Reader::new(b);
    let (mut k, mut v) = (String::new(), String::new());
    while let Some((field, val)) = r.next()? {
        match (field, val) {
            (1, Value::Bytes(s)) => k = as_string(s),
            (2, Value::Bytes(s)) => v = as_string(s),
            _ => {}
        }
    }
    Ok((k, v))
}

impl AppRequest {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.body.len() + 64);
        put_bytes_nonempty(&mut out, 1, self.verb.as_bytes());
        put_bytes_nonempty(&mut out, 2, self.path.as_bytes());
        for (k, v) in &self.headers {
            put_bytes(&mut out, 3, &encode_header(k, v));
        }
        put_bytes_nonempty(&mut out, 4, &self.body);
        put_uint(&mut out, 5, u64::from(self.end_body));
        out
    }

    pub fn decode(buf: &[u8]) -> PResult<Self> {
        let mut a = AppRequest::default();
        let mut r = Reader::new(buf);
        while let Some((field, v)) = r.next()? {
            match (field, v) {
                (1, Value::Bytes(b)) => a.verb = as_string(b),
                (2, Value::Bytes(b)) => a.path = as_string(b),
                (3, Value::Bytes(b)) => a.headers.push(decode_header(b)?),
                (4, Value::Bytes(b)) => a.body = b.to_vec(),
                (5, Value::Varint(n)) => a.end_body = n != 0,
                _ => {}
            }
        }
        Ok(a)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppResponse {
    pub status: i32,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub end_body: bool,
}

impl AppResponse {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        // int32: negative values are sign-extended to 10 bytes, as protobuf does
        if self.status != 0 {
            put_tag(&mut out, 1, 0);
            put_varint(&mut out, i64::from(self.status) as u64);
        }
        for (k, v) in &self.headers {
            put_bytes(&mut out, 2, &encode_header(k, v));
        }
        put_bytes_nonempty(&mut out, 3, &self.body);
        put_uint(&mut out, 4, u64::from(self.end_body));
        out
    }

    fn decode(buf: &[u8]) -> PResult<Self> {
        let mut a = AppResponse::default();
        let mut r = Reader::new(buf);
        while let Some((field, v)) = r.next()? {
            match (field, v) {
                (1, Value::Varint(n)) => a.status = n as i64 as i32,
                (2, Value::Bytes(b)) => a.headers.push(decode_header(b)?),
                (3, Value::Bytes(b)) => a.body = b.to_vec(),
                (4, Value::Varint(n)) => a.end_body = n != 0,
                _ => {}
            }
        }
        Ok(a)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BodyChunk {
    pub data: Vec<u8>,
    pub end_body: bool,
}

impl BodyChunk {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.data.len() + 8);
        put_bytes_nonempty(&mut out, 1, &self.data);
        put_uint(&mut out, 2, u64::from(self.end_body));
        out
    }

    fn decode(buf: &[u8]) -> PResult<Self> {
        let mut c = BodyChunk::default();
        let mut r = Reader::new(buf);
        while let Some((field, v)) = r.next()? {
            match (field, v) {
                (1, Value::Bytes(b)) => c.data = b.to_vec(),
                (2, Value::Varint(n)) => c.end_body = n != 0,
                _ => {}
            }
        }
        Ok(c)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reset {
    pub code: u32,
    pub reason: String,
}

impl Reset {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_uint(&mut out, 1, u64::from(self.code));
        put_bytes_nonempty(&mut out, 2, self.reason.as_bytes());
        out
    }

    fn decode(buf: &[u8]) -> PResult<Self> {
        let mut x = Reset::default();
        let mut r = Reader::new(buf);
        while let Some((field, v)) = r.next()? {
            match (field, v) {
                (1, Value::Varint(n)) => x.code = n as u32,
                (2, Value::Bytes(b)) => x.reason = as_string(b),
                _ => {}
            }
        }
        Ok(x)
    }

    pub fn code_name(&self) -> &'static str {
        match self.code {
            1 => "CANCELLED",
            2 => "TIMEOUT",
            3 => "PROTOCOL_ERROR",
            4 => "REFUSED_STREAM",
            5 => "INTERNAL_ERROR",
            6 => "SERVICE_UNAVAILABLE",
            _ => "UNSPECIFIED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameKind {
    Request(AppRequest),
    Response(AppResponse),
    Body(BodyChunk),
    Reset(Reset),
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceFrame {
    pub stream_id: i64,
    pub kind: FrameKind,
}

impl ServiceFrame {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_uint(&mut out, 1, self.stream_id as u64);
        match &self.kind {
            FrameKind::Request(r) => put_bytes(&mut out, 2, &r.encode()),
            FrameKind::Response(r) => put_bytes(&mut out, 3, &r.encode()),
            FrameKind::Body(b) => put_bytes(&mut out, 4, &b.encode()),
            FrameKind::Reset(x) => put_bytes(&mut out, 5, &x.encode()),
            FrameKind::Empty => {}
        }
        out
    }

    pub fn decode(buf: &[u8]) -> PResult<Self> {
        let mut sf = ServiceFrame {
            stream_id: 0,
            kind: FrameKind::Empty,
        };
        let mut r = Reader::new(buf);
        while let Some((field, v)) = r.next()? {
            match (field, v) {
                (1, Value::Varint(n)) => sf.stream_id = n as i64,
                (2, Value::Bytes(b)) => sf.kind = FrameKind::Request(AppRequest::decode(b)?),
                (3, Value::Bytes(b)) => sf.kind = FrameKind::Response(AppResponse::decode(b)?),
                (4, Value::Bytes(b)) => sf.kind = FrameKind::Body(BodyChunk::decode(b)?),
                (5, Value::Bytes(b)) => sf.kind = FrameKind::Reset(Reset::decode(b)?),
                _ => {}
            }
        }
        Ok(sf)
    }
}

/// The 34-byte payload of Noise msg1: field 1 (bytes) holding a 32-byte
/// client freshness nonce, `0a 20 <32 bytes>`. An empty payload makes the
/// server drop the connection (muse-ai-api, memory/phase-2).
pub fn msg1_payload(nonce: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(34);
    put_bytes(&mut out, 1, nonce);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msg1_payload_matches_the_wire_doc_layout() {
        let nonce = [0xabu8; 32];
        let p = msg1_payload(&nonce);
        assert_eq!(p.len(), 34);
        assert_eq!(&p[..2], &[0x0a, 0x20]);
        assert_eq!(&p[2..], &nonce);
    }

    #[test]
    fn a_daemon_service_request_omits_field_one_and_starts_at_0x12() {
        let sr = service_request(SERVICE_DAEMON, b"\x08\x01");
        assert_eq!(sr, vec![0x12, 0x02, 0x08, 0x01]);
        // a non-default service is written
        assert_eq!(service_request(1, b"")[..2], [0x08, 0x01]);
    }

    #[test]
    fn transport_frame_writes_zero_fields_and_round_trips() {
        let f = TransportFrame {
            chunk_id: 0,
            chunk_index: 0,
            total_chunks: 1,
            payload: vec![1, 2],
        };
        let bytes = f.encode();
        // explicit presence: chunk_id 0 and chunk_index 0 are still on the wire
        assert_eq!(
            bytes,
            vec![0x08, 0x00, 0x10, 0x00, 0x18, 0x01, 0x22, 0x02, 1, 2]
        );
        assert_eq!(TransportFrame::decode(&bytes).unwrap(), f);
        // a frame without total_chunks counts as a single chunk
        assert_eq!(
            TransportFrame::decode(&[0x22, 0x00]).unwrap().total_chunks,
            1
        );
    }

    #[test]
    fn application_request_layout_and_round_trip() {
        let req = AppRequest {
            verb: "POST".into(),
            path: "/x".into(),
            headers: vec![("accept".into(), "*/*".into())],
            body: br#"{"ping":1}"#.to_vec(),
            end_body: true,
        };
        let bytes = req.encode();
        // verb, then path, field by field
        assert_eq!(
            &bytes[..8],
            &[0x0a, 0x04, b'P', b'O', b'S', b'T', 0x12, 0x02]
        );
        assert_eq!(*bytes.last().unwrap(), 0x01);
        assert_eq!(bytes[bytes.len() - 2], 0x28); // field 5, varint
        assert_eq!(AppRequest::decode(&bytes).unwrap(), req);

        let sf = ServiceFrame {
            stream_id: 42,
            kind: FrameKind::Request(req.clone()),
        };
        let enc = sf.encode();
        assert_eq!(&enc[..2], &[0x08, 42]);
        assert_eq!(ServiceFrame::decode(&enc).unwrap(), sf);
        let text = String::from_utf8_lossy(&service_request(0, &enc)).into_owned();
        assert!(text.contains("/x") && text.contains("accept"));
    }

    #[test]
    fn server_frames_decode_every_kind_and_skip_unknown_fields() {
        let resp = ServiceFrame {
            stream_id: 7,
            kind: FrameKind::Response(AppResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: b"{}".to_vec(),
                end_body: false,
            }),
        };
        assert_eq!(ServiceFrame::decode(&resp.encode()).unwrap(), resp);

        let neg = AppResponse {
            status: -1,
            ..Default::default()
        };
        assert_eq!(AppResponse::decode(&neg.encode()).unwrap().status, -1);

        let body = ServiceFrame {
            stream_id: 7,
            kind: FrameKind::Body(BodyChunk {
                data: b"{\"event\":\"x\"}".to_vec(),
                end_body: true,
            }),
        };
        assert_eq!(ServiceFrame::decode(&body.encode()).unwrap(), body);

        let reset = ServiceFrame {
            stream_id: 0,
            kind: FrameKind::Reset(Reset {
                code: 3,
                reason: "empty frame kind".into(),
            }),
        };
        let mut enc = reset.encode();
        // an unknown field 9 (varint) and 10 (fixed32) the server might add
        enc.extend_from_slice(&[0x48, 0x05, 0x55, 1, 2, 3, 4]);
        let back = ServiceFrame::decode(&enc).unwrap();
        assert_eq!(back, reset);
        if let FrameKind::Reset(r) = back.kind {
            assert_eq!(r.code_name(), "PROTOCOL_ERROR");
        }

        // ServiceResponse wraps the frame in field 1
        let mut wrapped = Vec::new();
        put_bytes(&mut wrapped, 1, &resp.encode());
        assert_eq!(service_response_payload(&wrapped).unwrap(), resp.encode());
    }

    #[test]
    fn truncated_input_is_an_error_not_a_panic() {
        assert_eq!(
            ServiceFrame::decode(&[0x12, 0x05, 0x01]).unwrap_err(),
            ProtoError::Truncated
        );
        assert!(TransportFrame::decode(&[0x08]).is_err());
        assert!(ServiceFrame::decode(&[0x0b]).is_err()); // wire type 3 (group)
    }

    #[test]
    fn chunking_splits_at_48k_and_reassembles_in_any_order() {
        assert_eq!(chunk(1, &[1, 2, 3]).len(), 1);
        assert_eq!(chunk(1, &[]).len(), 1);
        assert_eq!(chunk(1, &vec![0u8; MAX_CHUNK_PAYLOAD]).len(), 1);
        assert_eq!(chunk(1, &vec![0u8; MAX_CHUNK_PAYLOAD + 1]).len(), 2);

        let payload: Vec<u8> = (0..100 * 1024).map(|i| (i % 251) as u8).collect();
        let frames = chunk(7, &payload);
        assert_eq!(frames.len(), 3);
        assert!(frames
            .iter()
            .all(|f| f.total_chunks == 3 && f.chunk_id == 7));
        assert!(frames.iter().all(|f| f.payload.len() <= MAX_CHUNK_PAYLOAD));

        // through the wire encoding, out of order, interleaved with another group
        let mut r = Reassembler::default();
        let other = chunk(8, &[9u8; MAX_CHUNK_PAYLOAD + 10]);
        let dec = |f: &TransportFrame| TransportFrame::decode(&f.encode()).unwrap();
        assert_eq!(r.push(dec(&frames[2])), None);
        assert_eq!(r.push(dec(&other[0])), None);
        assert_eq!(r.push(dec(&frames[0])), None);
        assert_eq!(r.open_groups(), 2);
        assert_eq!(r.push(dec(&frames[1])), Some(payload));
        assert_eq!(
            r.push(dec(&other[1])).unwrap().len(),
            MAX_CHUNK_PAYLOAD + 10
        );
        assert_eq!(r.open_groups(), 0);
    }

    #[test]
    fn malformed_framing_is_dropped() {
        let mut r = Reassembler::default();
        let bad = TransportFrame {
            chunk_id: 1,
            chunk_index: 3,
            total_chunks: 2,
            payload: vec![1],
        };
        assert_eq!(r.push(bad), None);
        let first = TransportFrame {
            chunk_id: 2,
            chunk_index: 0,
            total_chunks: 2,
            payload: vec![1],
        };
        assert_eq!(r.push(first), None);
        // same group, different total: dropped, group still waits for index 1
        let liar = TransportFrame {
            chunk_id: 2,
            chunk_index: 1,
            total_chunks: 3,
            payload: vec![2],
        };
        assert_eq!(r.push(liar), None);
        let ok = TransportFrame {
            chunk_id: 2,
            chunk_index: 1,
            total_chunks: 2,
            payload: vec![2],
        };
        assert_eq!(r.push(ok), Some(vec![1, 2]));
        // an open group flood is capped
        for id in 0..(Reassembler::MAX_OPEN as i64 + 10) {
            r.push(TransportFrame {
                chunk_id: 1000 + id,
                chunk_index: 0,
                total_chunks: 2,
                payload: vec![],
            });
        }
        assert!(r.open_groups() <= Reassembler::MAX_OPEN);
    }
}
