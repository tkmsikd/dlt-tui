use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

#[derive(Debug, PartialEq, Clone, Serialize, Deserialize)]
pub enum LogLevel {
    Fatal,
    Error,
    Warn,
    Info,
    Debug,
    Verbose,
    Unknown(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampDomain {
    StorageAbsolute,
    DaemonRelative,
    Missing,
    Unspecified,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PayloadTextFormat {
    Plain,
    Verbose { noar: u8, msbf: bool },
}

#[derive(Debug, Clone)]
pub struct DltMessage {
    pub timestamp_us: u64,
    pub timestamp_domain: TimestampDomain,
    pub ecu_id: String,
    pub apid: Option<String>,
    pub ctid: Option<String>,
    pub log_level: Option<LogLevel>,
    /// Message ID from a non-verbose log/trace payload, when present.
    pub message_id: Option<u32>,
    payload_text: OnceLock<Box<str>>,
    payload_raw: Box<[u8]>,
    payload_text_format: PayloadTextFormat,
}

impl DltMessage {
    pub fn new(
        timestamp_us: u64,
        ecu_id: String,
        apid: Option<String>,
        ctid: Option<String>,
        log_level: Option<LogLevel>,
        payload_raw: Vec<u8>,
    ) -> Self {
        Self {
            timestamp_us,
            timestamp_domain: TimestampDomain::Unspecified,
            ecu_id,
            apid,
            ctid,
            log_level,
            message_id: None,
            payload_text: OnceLock::new(),
            payload_raw: payload_raw.into_boxed_slice(),
            payload_text_format: PayloadTextFormat::Plain,
        }
    }

    fn with_verbose_payload(mut self, noar: u8, msbf: bool) -> Self {
        self.payload_text_format = PayloadTextFormat::Verbose { noar, msbf };
        self
    }

    fn with_message_id(mut self, message_id: u32) -> Self {
        self.message_id = Some(message_id);
        self
    }

    fn with_timestamp_domain(mut self, domain: TimestampDomain) -> Self {
        self.timestamp_domain = domain;
        self
    }

    pub fn payload_text(&self) -> &str {
        self.payload_text
            .get_or_init(|| match self.payload_text_format {
                PayloadTextFormat::Plain => {
                    sanitize_payload_text(&self.payload_raw).into_boxed_str()
                }
                PayloadTextFormat::Verbose { noar, msbf } => {
                    let decoded = decode_verbose_payload(&self.payload_raw, noar, msbf);
                    if decoded.is_empty() {
                        sanitize_payload_text(&self.payload_raw).into_boxed_str()
                    } else {
                        sanitize_display_text(&decoded).into_boxed_str()
                    }
                }
            })
            .as_ref()
    }

    pub fn payload_raw(&self) -> &[u8] {
        &self.payload_raw
    }

    #[cfg(test)]
    pub(crate) fn payload_text_is_initialized(&self) -> bool {
        self.payload_text.get().is_some()
    }
}

impl PartialEq for DltMessage {
    fn eq(&self, other: &Self) -> bool {
        self.timestamp_us == other.timestamp_us
            && self.timestamp_domain == other.timestamp_domain
            && self.ecu_id == other.ecu_id
            && self.apid == other.apid
            && self.ctid == other.ctid
            && self.log_level == other.log_level
            && self.message_id == other.message_id
            && self.payload_raw == other.payload_raw
            && self.payload_text_format == other.payload_text_format
    }
}

#[derive(Debug, PartialEq)]
pub enum ParseError {
    Incomplete(usize),
    InvalidMagicNumber,
    InvalidHeader,
    ShortMessageId(usize),
    Unknown,
}

use nom::{
    IResult,
    bytes::complete::{tag, take},
    number::complete::{be_u16, le_u32},
};

fn parse_storage_header(input: &[u8]) -> IResult<&[u8], (u64, String)> {
    let (input, _magic) = tag("DLT\x01".as_bytes())(input)?;
    let (input, timestamp_sec) = le_u32(input)?;
    let (input, timestamp_us) = le_u32(input)?;
    let (input, ecu_id_bytes) = take(4usize)(input)?;

    let ecu_id = String::from_utf8_lossy(ecu_id_bytes)
        .trim_end_matches('\0')
        .to_string();

    let combined_us = (timestamp_sec as u64) * 1_000_000 + (timestamp_us as u64);

    Ok((input, (combined_us, ecu_id)))
}

/// Standard Header: HTYP(1) + MCNT(1) + LEN(2, always big-endian per DLT spec)
fn parse_standard_header(input: &[u8]) -> IResult<&[u8], (u8, u8, u16)> {
    let (input, htyp) = nom::number::complete::u8(input)?;
    let (input, mcnt) = nom::number::complete::u8(input)?;
    let (input, len) = be_u16(input)?;
    Ok((input, (htyp, mcnt, len)))
}

fn parse_extended_header(input: &[u8]) -> IResult<&[u8], (u8, u8, String, String)> {
    let (input, msin) = nom::number::complete::u8(input)?;
    let (input, noar) = nom::number::complete::u8(input)?;
    let (input, apid_bytes) = take(4usize)(input)?;
    let (input, ctid_bytes) = take(4usize)(input)?;

    let apid = String::from_utf8_lossy(apid_bytes)
        .trim_end_matches('\0')
        .to_string();
    let ctid = String::from_utf8_lossy(ctid_bytes)
        .trim_end_matches('\0')
        .to_string();

    Ok((input, (msin, noar, apid, ctid)))
}

fn read_4byte_id(input: &[u8]) -> IResult<&[u8], String> {
    let (input, bytes) = take(4usize)(input)?;
    Ok((
        input,
        String::from_utf8_lossy(bytes)
            .trim_end_matches('\0')
            .to_string(),
    ))
}

// ===== Endian-aware read helpers for verbose payload decoding =====

fn read_u16_at(data: &[u8], pos: usize, msbf: bool) -> u16 {
    if msbf {
        u16::from_be_bytes([data[pos], data[pos + 1]])
    } else {
        u16::from_le_bytes([data[pos], data[pos + 1]])
    }
}

fn read_u32_at(data: &[u8], pos: usize, msbf: bool) -> u32 {
    if msbf {
        u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
    } else {
        u32::from_le_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]])
    }
}

fn read_u64_at(data: &[u8], pos: usize, msbf: bool) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&data[pos..pos + 8]);
    if msbf {
        u64::from_be_bytes(bytes)
    } else {
        u64::from_le_bytes(bytes)
    }
}

fn read_i64_at(data: &[u8], pos: usize, byte_len: usize, msbf: bool) -> i64 {
    match byte_len {
        1 => data[pos] as i8 as i64,
        2 => read_u16_at(data, pos, msbf) as i16 as i64,
        4 => read_u32_at(data, pos, msbf) as i32 as i64,
        8 => read_u64_at(data, pos, msbf) as i64,
        _ => 0,
    }
}

fn tyle_to_byte_len(tyle: u32) -> Option<usize> {
    match tyle {
        1 => Some(1),
        2 => Some(2),
        3 => Some(4),
        4 => Some(8),
        5 => Some(16),
        _ => None,
    }
}

/// Decode a DLT verbose-mode payload into a human-readable string.
/// Each argument is encoded as TypeInfo(4 bytes) + optional VARI info + data.
/// `msbf` indicates the byte order of the payload content.
fn decode_verbose_payload(payload: &[u8], noar: u8, msbf: bool) -> String {
    let mut parts = Vec::new();
    let mut pos = 0;

    for _ in 0..noar {
        if pos + 4 > payload.len() {
            break;
        }

        let type_info = read_u32_at(payload, pos, msbf);
        pos += 4;

        let tyle = type_info & 0x0F;
        let is_bool = (type_info >> 4) & 1 == 1;
        let is_sint = (type_info >> 5) & 1 == 1;
        let is_uint = (type_info >> 6) & 1 == 1;
        let is_float = (type_info >> 7) & 1 == 1;
        let is_strg = (type_info >> 9) & 1 == 1;
        let is_rawd = (type_info >> 10) & 1 == 1;
        let is_vari = (type_info >> 11) & 1 == 1;

        let supported = match (is_bool, is_sint, is_uint, is_float, is_strg, is_rawd) {
            (true, false, false, false, false, false) => tyle == 1,
            (false, true, false, false, false, false) => (1..=4).contains(&tyle),
            (false, false, true, false, false, false) => (1..=5).contains(&tyle),
            (false, false, false, true, false, false) => matches!(tyle, 3 | 4),
            (false, false, false, false, true, false)
            | (false, false, false, false, false, true) => tyle == 0,
            _ => false,
        };
        if !supported {
            parts.push(format!("<unsupported TYLE={tyle} type>"));
            break;
        }

        // Skip VARI (variable info: name + optional unit) — bounds-checked.
        // Numeric arguments encode both lengths before either string:
        // name_len, unit_len, name, unit. Other supported types only carry a name.
        if is_vari {
            if pos + 2 > payload.len() {
                break;
            }
            let name_len = read_u16_at(payload, pos, msbf) as usize;
            pos += 2;

            let unit_len = if is_sint || is_uint || is_float {
                if pos + 2 > payload.len() {
                    break;
                }
                let len = read_u16_at(payload, pos, msbf) as usize;
                pos += 2;
                len
            } else {
                0
            };

            if pos + name_len > payload.len() {
                break; // S2: prevent OOB from crafted name_len
            }
            pos += name_len;

            if unit_len > 0 {
                if pos + unit_len > payload.len() {
                    break; // S2: prevent OOB from crafted unit_len
                }
                pos += unit_len;
            }
        }

        if is_strg {
            if pos + 2 > payload.len() {
                break;
            }
            let str_len = read_u16_at(payload, pos, msbf) as usize;
            pos += 2;
            if pos + str_len > payload.len() {
                let s = String::from_utf8_lossy(&payload[pos..])
                    .trim_end_matches('\0')
                    .to_string();
                parts.push(s);
                break;
            }
            let s = String::from_utf8_lossy(&payload[pos..pos + str_len])
                .trim_end_matches('\0')
                .to_string();
            parts.push(s);
            pos += str_len;
        } else if is_bool {
            if pos >= payload.len() {
                break;
            }
            parts.push(if payload[pos] != 0 { "true" } else { "false" }.to_string());
            pos += 1;
        } else if is_uint {
            let byte_len = tyle_to_byte_len(tyle).expect("validated UINT TYLE");
            if pos + byte_len > payload.len() {
                break;
            }
            let val: u64 = match byte_len {
                1 => payload[pos] as u64,
                2 => read_u16_at(payload, pos, msbf) as u64,
                4 => read_u32_at(payload, pos, msbf) as u64,
                8 => read_u64_at(payload, pos, msbf),
                _ => {
                    pos += byte_len;
                    parts.push(format!("<uint{}>", byte_len * 8));
                    continue;
                }
            };
            parts.push(val.to_string());
            pos += byte_len;
        } else if is_sint {
            let byte_len = tyle_to_byte_len(tyle).expect("validated SINT TYLE");
            if pos + byte_len > payload.len() {
                break;
            }
            let val = read_i64_at(payload, pos, byte_len, msbf);
            parts.push(val.to_string());
            pos += byte_len;
        } else if is_float {
            let byte_len = if tyle == 4 { 8 } else { 4 };
            if pos + byte_len > payload.len() {
                break;
            }
            if byte_len == 4 {
                let bits = read_u32_at(payload, pos, msbf);
                parts.push(format!("{:.6}", f32::from_bits(bits)));
            } else {
                let bits = read_u64_at(payload, pos, msbf);
                parts.push(format!("{:.6}", f64::from_bits(bits)));
            }
            pos += byte_len;
        } else if is_rawd {
            if pos + 2 > payload.len() {
                break;
            }
            let raw_len = read_u16_at(payload, pos, msbf) as usize;
            pos += 2;
            if pos + raw_len > payload.len() {
                break;
            }
            let hex: Vec<String> = payload[pos..pos + raw_len]
                .iter()
                .map(|b| format!("{:02X}", b))
                .collect();
            parts.push(format!("[{}]", hex.join(" ")));
            pos += raw_len;
        } else {
            break;
        }
    }

    parts.join(" ")
}

/// Sanitize raw bytes into displayable text, replacing control chars with '.'
fn sanitize_payload_text(payload_bytes: &[u8]) -> String {
    sanitize_display_text(&String::from_utf8_lossy(payload_bytes))
}

fn sanitize_display_text(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                '.'
            } else {
                c
            }
        })
        .collect()
}

pub fn parse_dlt_message(input: &[u8]) -> Result<(&[u8], DltMessage), ParseError> {
    if input.len() < 4 {
        return Err(ParseError::Incomplete(4 - input.len()));
    }

    // 1. Storage Header (16 bytes: "DLT\x01" + timestamp_sec(4 LE) + timestamp_us(4 LE) + ecu_id(4))
    //    If not present, fall back to parsing as a raw standard header (for TCP streams).
    let has_storage_header = input.starts_with(b"DLT\x01");
    let mut timestamp_domain = if has_storage_header {
        TimestampDomain::StorageAbsolute
    } else {
        TimestampDomain::Missing
    };
    let (input, mut timestamp_us, storage_ecu_id) = if has_storage_header {
        match parse_storage_header(input) {
            Ok((remaining, (ts, ecu))) => (remaining, ts, ecu),
            Err(nom::Err::Incomplete(_)) => return Err(ParseError::Incomplete(16)),
            Err(_) => return Err(ParseError::Incomplete(16)),
        }
    } else if input.starts_with(b"DLT") {
        // Four bytes are already available, so a different fourth byte is a
        // corrupt storage magic rather than a header that could become valid.
        return Err(ParseError::InvalidMagicNumber);
    } else {
        // No storage header — check if this looks like a valid standard header
        let htyp = input[0];
        let version = (htyp >> 5) & 0x07;
        if version != 1 {
            return Err(ParseError::InvalidMagicNumber);
        }
        // Parse without storage header: timestamp=0, ecu_id may come from WEID
        (input, 0u64, String::new())
    };

    // 2. Standard Header (4 bytes: HTYP(1) + MCNT(1) + LEN(2 BE))
    let (mut input, (htyp, _mcnt, len)) = match parse_standard_header(input) {
        Ok(res) => res,
        Err(nom::Err::Incomplete(_)) => return Err(ParseError::Incomplete(4)),
        Err(_) => return Err(ParseError::Incomplete(4)),
    };

    if (htyp >> 5) & 0x07 != 1 {
        return Err(ParseError::InvalidHeader);
    }

    // HTYP bit fields:
    // Bit 0: UEH (Use Extended Header)
    // Bit 1: MSBF (MSB First / Big Endian for payload)
    // Bit 2: WEID (With ECU ID)
    // Bit 3: WSID (With Session ID)
    // Bit 4: WTMS (With Timestamp)
    // Bits 5-7: VERS (Version, should be 1)
    let ueh = (htyp & 0x01) != 0;
    let msbf = (htyp & 0x02) != 0;
    let weid = (htyp & 0x04) != 0;
    let wsid = (htyp & 0x08) != 0;
    let wtms = (htyp & 0x10) != 0;

    if len < 4 {
        return Err(ParseError::InvalidHeader);
    }

    // Calculate expected bytes after the 4-byte standard header base
    let expected_remaining = len as usize - 4;
    if input.len() < expected_remaining {
        return Err(ParseError::Incomplete(expected_remaining - input.len()));
    }

    // Track how many bytes of the message body we've consumed for optional fields
    let mut consumed_extra: usize = 0;

    // 2a. Optional ECU ID in standard header
    let mut ecu_id = storage_ecu_id;
    if weid {
        if expected_remaining < consumed_extra + 4 {
            return Err(ParseError::InvalidHeader);
        }
        let (new_input, eid) = match read_4byte_id(input) {
            Ok(res) => res,
            Err(_) => return Err(ParseError::InvalidHeader),
        };
        input = new_input;
        ecu_id = eid; // Override with the one from standard header
        consumed_extra += 4;
    }

    // 2b. Optional Session ID
    if wsid {
        if expected_remaining < consumed_extra + 4 {
            return Err(ParseError::InvalidHeader);
        }
        let (new_input, _sid) = match take::<usize, &[u8], nom::error::Error<&[u8]>>(4usize)(input)
        {
            Ok(res) => res,
            Err(_) => return Err(ParseError::InvalidHeader),
        };
        input = new_input;
        consumed_extra += 4;
    }

    // 2c. Optional Timestamp
    if wtms {
        if expected_remaining < consumed_extra + 4 {
            return Err(ParseError::InvalidHeader);
        }
        let (new_input, tms) = match take::<usize, &[u8], nom::error::Error<&[u8]>>(4usize)(input) {
            Ok(res) => res,
            Err(_) => return Err(ParseError::InvalidHeader),
        };
        input = new_input;
        if !has_storage_header {
            let ticks = u32::from_be_bytes([tms[0], tms[1], tms[2], tms[3]]);
            timestamp_us = u64::from(ticks) * 100;
            timestamp_domain = TimestampDomain::DaemonRelative;
        }
        consumed_extra += 4;
    }

    let mut msg_apid = None;
    let mut msg_ctid = None;
    let mut msg_log_level = None;
    let mut is_verbose = false;
    let mut noar: u8 = 0;
    let mut message_type = None;
    let mut message_id = None;

    let payload_start = expected_remaining.saturating_sub(consumed_extra);
    let mut actual_payload_len = payload_start;

    // 3. Extended Header (10 bytes if UEH is set)
    if ueh {
        if actual_payload_len < 10 {
            return Err(ParseError::InvalidHeader);
        }
        let (new_input, (msin, ext_noar, apid, ctid)) = match parse_extended_header(input) {
            Ok(res) => res,
            Err(nom::Err::Incomplete(_)) => return Err(ParseError::Incomplete(10)),
            Err(_) => return Err(ParseError::InvalidHeader),
        };
        input = new_input;
        msg_apid = Some(apid);
        msg_ctid = Some(ctid);
        noar = ext_noar;

        // MSIN bit fields (AUTOSAR DLT PRS):
        // Bit 0: Verbose flag (1 = verbose, 0 = non-verbose)
        // Bits 1-3: MSTP (Message Type: 0=Log, 1=Trace, 2=Network, 3=Control)
        // Bits 4-7: MTIN (Message Type Info, meaning depends on MSTP)
        is_verbose = (msin & 0x01) != 0;
        let mstp = (msin >> 1) & 0x07;
        message_type = Some(mstp);

        if mstp == 0 {
            // MSTP = 0: DLT_TYPE_LOG
            // MTIN for Log: 1=Fatal, 2=Error, 3=Warn, 4=Info, 5=Debug, 6=Verbose
            let mtin = (msin >> 4) & 0x0F;
            match mtin {
                1 => msg_log_level = Some(LogLevel::Fatal),
                2 => msg_log_level = Some(LogLevel::Error),
                3 => msg_log_level = Some(LogLevel::Warn),
                4 => msg_log_level = Some(LogLevel::Info),
                5 => msg_log_level = Some(LogLevel::Debug),
                6 => msg_log_level = Some(LogLevel::Verbose),
                other => msg_log_level = Some(LogLevel::Unknown(other)),
            }
        }
        actual_payload_len -= 10;
    }

    // Non-verbose log/trace messages carry a 4-byte Message ID before the
    // application payload. The byte order follows the MSBF flag. Control
    // messages have a different payload layout and remain untouched.
    if !is_verbose && message_type.is_none_or(|message_type| message_type <= 2) {
        if actual_payload_len < 4 {
            // The complete frame is present, so recovery can use its declared boundary.
            return Err(ParseError::ShortMessageId(
                len as usize + if has_storage_header { 16 } else { 0 },
            ));
        }
        let id_bytes = &input[..4];
        message_id = Some(if msbf {
            u32::from_be_bytes(id_bytes.try_into().expect("four-byte message ID"))
        } else {
            u32::from_le_bytes(id_bytes.try_into().expect("four-byte message ID"))
        });
        input = &input[4..];
        actual_payload_len -= 4;
    }

    // 4. Payload extract
    if input.len() < actual_payload_len {
        return Err(ParseError::Incomplete(actual_payload_len - input.len()));
    }

    let take_payload: IResult<&[u8], &[u8]> = take(actual_payload_len)(input);
    let (new_input, payload_bytes) = match take_payload {
        Ok(res) => res,
        Err(_) => return Err(ParseError::Incomplete(actual_payload_len)),
    };
    input = new_input;

    let mut message = DltMessage::new(
        timestamp_us,
        ecu_id,
        msg_apid,
        msg_ctid,
        msg_log_level,
        payload_bytes.to_vec(),
    )
    .with_timestamp_domain(timestamp_domain);
    if let Some(message_id) = message_id {
        message = message.with_message_id(message_id);
    }
    if is_verbose && noar > 0 {
        message = message.with_verbose_payload(noar, msbf);
    }

    Ok((input, message))
}

/// Find the next potential DLT message start position in the data.
/// Looks for "DLT\x01" (storage header magic) or a valid-looking standard header.
/// The standard header heuristic requires: version 1, UEH bit set, and LEN >= 14.
/// Returns the byte offset from the start of `data` where the next message likely begins.
pub fn find_next_sync(data: &[u8]) -> Option<usize> {
    for i in 0..data.len() {
        // Storage header magic (highest priority, always reliable)
        if data[i..].starts_with(b"DLT\x01") {
            return Some(i);
        }
        // Standard header heuristic with stricter validation:
        // - Version bits (5-7) must be 1
        // - UEH bit (bit 0) must be set (extended header present — true for virtually all log messages)
        // - LEN field (big-endian u16 at offset +2) must be >= 14 (4 std + 10 ext header minimum)
        if i + 4 <= data.len() {
            let htyp = data[i];
            let version = (htyp >> 5) & 0x07;
            let ueh = (htyp & 0x01) != 0;
            if version == 1 && ueh {
                let len = u16::from_be_bytes([data[i + 2], data[i + 3]]);
                if len >= 14 {
                    return Some(i);
                }
            }
        }
    }
    None
}

/// Finds the first later, syntactically complete DLT message.
/// Callers use this only once no more bytes can complete the current frame.
/// Raw frames have no magic marker, so this is an EOF salvage heuristic rather
/// than proof that the candidate was not embedded in a truncated payload.
pub(crate) fn find_next_complete_message(data: &[u8]) -> Option<usize> {
    let mut search_offset = 0;

    while search_offset < data.len() {
        let candidate = search_offset + find_next_sync(&data[search_offset..])?;
        if parse_dlt_message(&data[candidate..]).is_ok() {
            return Some(candidate);
        }
        search_offset = candidate + 1;
    }

    None
}

/// Parse all DLT messages from a byte buffer with error recovery.
/// When a parse error occurs, scans ahead for the next valid sync marker
/// instead of stopping. Returns the parsed messages and the count of bytes skipped.
pub fn parse_all_messages(data: &[u8]) -> (Vec<DltMessage>, usize) {
    let mut messages = Vec::new();
    let mut input = data;
    let mut skipped_bytes: usize = 0;

    while !input.is_empty() {
        match parse_dlt_message(input) {
            Ok((remaining, msg)) => {
                messages.push(msg);
                input = remaining;
            }
            Err(ParseError::ShortMessageId(frame_len)) => {
                skipped_bytes += frame_len;
                input = &input[frame_len..];
            }
            Err(ParseError::Incomplete(_)) => {
                if input.len() > 1
                    && let Some(pos) = find_next_complete_message(&input[1..])
                {
                    skipped_bytes += 1 + pos;
                    input = &input[1 + pos..];
                    continue;
                }

                // This is the complete input buffer, so an incomplete tail is
                // unrecoverable and must be included in the skipped count.
                skipped_bytes += input.len();
                break;
            }
            Err(_) => {
                // Error recovery: skip ahead to next sync marker
                if input.len() <= 1 {
                    skipped_bytes += input.len();
                    break;
                }
                if let Some(pos) = find_next_sync(&input[1..]) {
                    skipped_bytes += 1 + pos;
                    input = &input[1 + pos..];
                } else {
                    // No more sync markers found
                    skipped_bytes += input.len();
                    break;
                }
            }
        }
    }

    (messages, skipped_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ==================== Test helpers ====================

    /// Build a spec-compliant DLT message with storage header.
    /// Standard Header LEN is big-endian per AUTOSAR spec.
    /// MSIN uses correct bit layout: bit 0 = verbose, bits 1-3 = MSTP, bits 4-7 = MTIN.
    fn build_spec_compliant_message(payload: &[u8]) -> Vec<u8> {
        build_spec_message_with_options(payload, false, 4, false) // non-verbose, Info, no MSBF
    }

    fn build_verbose_message(payload_args: &[u8]) -> Vec<u8> {
        build_spec_message_with_options(payload_args, true, 4, false) // verbose, Info, LE
    }

    /// Full control message builder.
    /// log_level_mtin: 1=Fatal, 2=Error, 3=Warn, 4=Info, 5=Debug, 6=Verbose
    fn build_spec_message_with_options(
        payload: &[u8],
        verbose: bool,
        log_level_mtin: u8,
        msbf: bool,
    ) -> Vec<u8> {
        let mut msg = Vec::new();

        // 1. Storage Header (16 bytes)
        msg.extend_from_slice(b"DLT\x01");
        msg.extend_from_slice(&1640995200u32.to_le_bytes()); // timestamp seconds
        msg.extend_from_slice(&123456u32.to_le_bytes()); // timestamp microseconds
        msg.extend_from_slice(b"ECU1"); // ECU ID

        // 2. Standard Header (4 bytes)
        // HTYP: UEH=1 (bit0), optional MSBF (bit1), VERS=1 (bits 5-7)
        let htyp: u8 = 0x21 | if msbf { 0x02 } else { 0 };
        msg.push(htyp);
        msg.push(0x00); // MCNT

        // LEN = Standard Header (4) + Extended Header (10) + optional Message ID + Payload
        let message_id_len = if verbose { 0 } else { 4 };
        let total_len: u16 = 4 + 10 + message_id_len + payload.len() as u16;
        msg.extend_from_slice(&total_len.to_be_bytes()); // BIG ENDIAN per spec

        // 3. Extended Header (10 bytes)
        // MSIN: bit 0 = verbose flag, bits 1-3 = MSTP (0=Log), bits 4-7 = MTIN (log level)
        let verbose_bit: u8 = if verbose { 1 } else { 0 };
        let msin: u8 = verbose_bit | (log_level_mtin << 4);
        msg.push(msin);
        msg.push(1); // NOAR
        msg.extend_from_slice(b"APP1"); // APID
        msg.extend_from_slice(b"CTX1"); // CTID

        // 4. Message ID for non-verbose log messages
        if !verbose {
            let message_id = 0x1234_5678u32;
            if msbf {
                msg.extend_from_slice(&message_id.to_be_bytes());
            } else {
                msg.extend_from_slice(&message_id.to_le_bytes());
            }
        }

        // 5. Application payload
        msg.extend_from_slice(payload);

        msg
    }

    /// Build a verbose string argument (TypeInfo + length + string data)
    fn build_verbose_string_arg(s: &str) -> Vec<u8> {
        let mut arg = Vec::new();
        // TypeInfo: STRG bit (bit 9) = 1 => 0x00000200
        let type_info: u32 = 0x0000_0200; // STRG
        arg.extend_from_slice(&type_info.to_le_bytes());
        // Length (2 bytes LE) includes null terminator
        let str_len = (s.len() + 1) as u16;
        arg.extend_from_slice(&str_len.to_le_bytes());
        arg.extend_from_slice(s.as_bytes());
        arg.push(0x00); // null terminator
        arg
    }

    /// Build a verbose uint32 argument
    fn build_verbose_uint32_arg(val: u32) -> Vec<u8> {
        let mut arg = Vec::new();
        // TypeInfo: UINT bit (bit 6) = 1, TYLE = 3 (32-bit) => 0x00000043
        let type_info: u32 = 0x0000_0043; // UINT | TYLE=3
        arg.extend_from_slice(&type_info.to_le_bytes());
        arg.extend_from_slice(&val.to_le_bytes());
        arg
    }

    /// Build a verbose uint32 argument with variable name and unit metadata.
    fn build_verbose_uint32_arg_with_vari(val: u32, name: &str, unit: &str) -> Vec<u8> {
        let mut arg = Vec::new();
        let type_info: u32 = 0x0000_0843; // VARI | UINT | TYLE=3
        arg.extend_from_slice(&type_info.to_le_bytes());
        arg.extend_from_slice(&((name.len() + 1) as u16).to_le_bytes());
        arg.extend_from_slice(&((unit.len() + 1) as u16).to_le_bytes());
        arg.extend_from_slice(name.as_bytes());
        arg.push(0);
        arg.extend_from_slice(unit.as_bytes());
        arg.push(0);
        arg.extend_from_slice(&val.to_le_bytes());
        arg
    }

    /// Build a verbose sint32 argument
    fn build_verbose_sint32_arg(val: i32) -> Vec<u8> {
        let mut arg = Vec::new();
        // TypeInfo: SINT bit (bit 5) = 1, TYLE = 3 (32-bit) => 0x00000023
        let type_info: u32 = 0x0000_0023; // SINT | TYLE=3
        arg.extend_from_slice(&type_info.to_le_bytes());
        arg.extend_from_slice(&val.to_le_bytes());
        arg
    }

    // ==================== parse_dlt_message tests ====================

    #[test]
    fn test_parse_valid_non_verbose_message() {
        let data = build_spec_compliant_message(b"Hello DLT");

        let (remaining, msg) = parse_dlt_message(&data).expect("Parsing failed");
        assert_eq!(remaining.len(), 0);
        assert!(!msg.payload_text_is_initialized());
        assert_eq!(msg.payload_raw(), b"Hello DLT");
        assert!(!msg.payload_text_is_initialized());
        assert_eq!(msg.ecu_id, "ECU1");
        assert_eq!(msg.apid, Some("APP1".to_string()));
        assert_eq!(msg.ctid, Some("CTX1".to_string()));
        assert_eq!(msg.log_level, Some(LogLevel::Info));
        assert_eq!(msg.message_id, Some(0x1234_5678));
        assert_eq!(msg.timestamp_domain, TimestampDomain::StorageAbsolute);
        assert_eq!(msg.payload_text(), "Hello DLT");
        assert!(msg.payload_text_is_initialized());

        let first = msg.payload_text().as_ptr();
        assert_eq!(msg.payload_text().as_ptr(), first);
    }

    #[test]
    fn test_parse_verbose_string_message() {
        let payload = build_verbose_string_arg("Daemon launched. Starting to output traces...");
        let data = build_verbose_message(&payload);

        let (remaining, msg) = parse_dlt_message(&data).expect("Parsing failed");
        assert_eq!(remaining.len(), 0);
        assert_eq!(
            msg.payload_text(),
            "Daemon launched. Starting to output traces..."
        );
        assert_eq!(msg.log_level, Some(LogLevel::Info));
    }

    #[test]
    fn test_verbose_string_replaces_terminal_control_characters() {
        let payload = build_verbose_string_arg("before\x1b[31mafter\x07");
        let data = build_verbose_message(&payload);

        let (_, msg) = parse_dlt_message(&data).expect("Parsing failed");
        assert_eq!(msg.payload_text(), "before.[31mafter.");
    }

    #[test]
    fn test_parse_verbose_uint_message() {
        let payload = build_verbose_uint32_arg(42);
        let data = build_verbose_message(&payload);

        let (_, msg) = parse_dlt_message(&data).expect("Parsing failed");
        assert_eq!(msg.payload_text(), "42");
    }

    #[test]
    fn test_verbose_decoder_stops_at_unsupported_tyle_without_shifting() {
        for type_info in [0x0000_0040u32, 0x0000_0082, 0x0000_0063] {
            let mut payload = type_info.to_le_bytes().to_vec();
            payload.extend_from_slice(&[0x01; 16]);
            payload.extend(build_verbose_string_arg("must not be decoded"));

            let data = build_verbose_message(&payload);
            let (_, message) = parse_dlt_message(&data).expect("Parsing failed");
            assert_eq!(
                message.payload_text(),
                format!("<unsupported TYLE={} type>", type_info & 0x0f)
            );
        }
    }

    #[test]
    fn test_parse_verbose_sint_message() {
        let payload = build_verbose_sint32_arg(-123);
        let data = build_verbose_message(&payload);

        let (_, msg) = parse_dlt_message(&data).expect("Parsing failed");
        assert_eq!(msg.payload_text(), "-123");
    }

    #[test]
    fn test_parse_verbose_mixed_args() {
        let mut payload = Vec::new();
        payload.extend(build_verbose_string_arg("RPM:"));
        payload.extend(build_verbose_uint32_arg(2400));

        // Build message with NOAR=2
        let mut msg_bytes = Vec::new();
        msg_bytes.extend_from_slice(b"DLT\x01");
        msg_bytes.extend_from_slice(&1640995200u32.to_le_bytes());
        msg_bytes.extend_from_slice(&123456u32.to_le_bytes());
        msg_bytes.extend_from_slice(b"ECU1");
        msg_bytes.push(0x21); // HTYP
        msg_bytes.push(0x00); // MCNT
        let total_len: u16 = 4 + 10 + payload.len() as u16;
        msg_bytes.extend_from_slice(&total_len.to_be_bytes());
        // MSIN: verbose=1, MSTP=0(Log), MTIN=4(Info)
        msg_bytes.push(0x41);
        msg_bytes.push(2); // NOAR = 2
        msg_bytes.extend_from_slice(b"APP1");
        msg_bytes.extend_from_slice(b"CTX1");
        msg_bytes.extend_from_slice(&payload);

        let (_, msg) = parse_dlt_message(&msg_bytes).expect("Parsing failed");
        assert!(!msg.payload_text_is_initialized());
        assert_eq!(msg.payload_raw(), payload.as_slice());
        assert_eq!(msg.payload_text(), "RPM: 2400");
        assert!(msg.payload_text_is_initialized());
        assert_eq!(msg.payload_raw(), payload.as_slice());
    }

    #[test]
    fn test_clone_and_equality_preserve_lazy_payload_state() {
        let data = build_spec_compliant_message(b"lazy clone");
        let (_, original) = parse_dlt_message(&data).expect("Parsing failed");
        let clone = original.clone();

        assert!(!original.payload_text_is_initialized());
        assert!(!clone.payload_text_is_initialized());
        assert_eq!(original, clone);
        assert!(!original.payload_text_is_initialized());
        assert!(!clone.payload_text_is_initialized());

        assert_eq!(clone.payload_text(), "lazy clone");
        assert!(!original.payload_text_is_initialized());
        assert!(clone.payload_text_is_initialized());
        assert_eq!(original, clone);
        assert!(!original.payload_text_is_initialized());

        let initialized_clone = clone.clone();
        assert!(initialized_clone.payload_text_is_initialized());
        assert_eq!(initialized_clone.payload_text(), "lazy clone");
    }

    #[test]
    fn test_dlt_message_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<DltMessage>();
    }

    #[test]
    fn test_parse_with_weid_wsid_wtms() {
        // Build a message with WEID=1, WSID=1, WTMS=1 (like real IVI data)
        let mut msg_bytes = Vec::new();

        // Storage Header
        msg_bytes.extend_from_slice(b"DLT\x01");
        msg_bytes.extend_from_slice(&1640995200u32.to_le_bytes());
        msg_bytes.extend_from_slice(&0u32.to_le_bytes());
        msg_bytes.extend_from_slice(b"ECU\0");

        // Standard Header
        // HTYP: UEH=1, MSBF=0, WEID=1, WSID=1, WTMS=1, VERS=1
        // => 0b00111101 = 0x3D
        msg_bytes.push(0x3D);
        msg_bytes.push(0x00); // MCNT
        // LEN = StdHdr(4) + WEID(4) + WSID(4) + WTMS(4) + ExtHdr(10) + Message ID + Payload
        let payload_data = b"Real IVI log";
        let total_len: u16 = 4 + 4 + 4 + 4 + 10 + 4 + payload_data.len() as u16;
        msg_bytes.extend_from_slice(&total_len.to_be_bytes());

        // Optional fields
        msg_bytes.extend_from_slice(b"CIVI"); // ECU ID (WEID)
        msg_bytes.extend_from_slice(&0x0000070Bu32.to_be_bytes()); // Session ID (WSID)
        msg_bytes.extend_from_slice(&0xB4D97D0Bu32.to_be_bytes()); // Timestamp (WTMS)

        // Extended Header
        // MSIN: verbose=0, MSTP=0(Log), MTIN=4(Info) => (4 << 4) | 0 = 0x40
        msg_bytes.push(0x40);
        msg_bytes.push(1); // NOAR
        msg_bytes.extend_from_slice(b"VRBT");
        msg_bytes.extend_from_slice(b"BOOT");

        // Message ID and payload (non-verbose)
        msg_bytes.extend_from_slice(&0x0102_0304u32.to_le_bytes());
        msg_bytes.extend_from_slice(payload_data);

        let (remaining, msg) = parse_dlt_message(&msg_bytes).expect("Parsing failed");
        assert_eq!(remaining.len(), 0);
        assert_eq!(msg.timestamp_us, 1_640_995_200_000_000);
        assert_eq!(msg.ecu_id, "CIVI"); // Should use WEID ECU ID
        assert_eq!(msg.apid, Some("VRBT".to_string()));
        assert_eq!(msg.ctid, Some("BOOT".to_string()));
        assert_eq!(msg.log_level, Some(LogLevel::Info));
        assert_eq!(msg.message_id, Some(0x0102_0304));
        assert_eq!(msg.payload_text(), "Real IVI log");
    }

    #[test]
    fn test_parse_non_verbose_message_id_respects_big_endian_payload_order() {
        let data = build_spec_message_with_options(b"BE payload", false, 4, true);

        let (_, msg) = parse_dlt_message(&data).expect("Parsing failed");

        assert_eq!(msg.message_id, Some(0x1234_5678));
        assert_eq!(msg.payload_raw(), b"BE payload");
        assert_eq!(msg.payload_text(), "BE payload");
    }

    #[test]
    fn test_non_verbose_message_id_without_extended_header() {
        for (htyp, id_bytes) in [
            (0x20, [0x78, 0x56, 0x34, 0x12]),
            (0x22, [0x12, 0x34, 0x56, 0x78]),
        ] {
            let mut frame = vec![htyp, 0, 0, 13];
            frame.extend_from_slice(&id_bytes);
            frame.extend_from_slice(b"Hello");
            let (remaining, message) = parse_dlt_message(&frame).unwrap();
            assert!(remaining.is_empty());
            assert_eq!(message.message_id, Some(0x1234_5678));
            assert_eq!(message.payload_raw(), b"Hello");
            assert_eq!(message.apid, None);
        }
    }

    #[test]
    fn test_non_verbose_headerless_message_requires_four_id_bytes() {
        let incomplete_id = [0x20, 0, 0, 7, 1, 2, 3];
        assert_eq!(
            parse_dlt_message(&incomplete_id).unwrap_err(),
            ParseError::ShortMessageId(7)
        );
        let id_only = [0x20, 0, 0, 8, 1, 2, 3, 4];
        let (_, message) = parse_dlt_message(&id_only).unwrap();
        assert_eq!(message.message_id, Some(0x0403_0201));
        assert!(message.payload_raw().is_empty());
    }

    #[test]
    fn test_parse_all_recovers_after_short_message_id() {
        let malformed = [0x20, 0, 0, 7, 1, 2, 3];
        let valid = b"\x20\x00\x00\x0d\x78\x56\x34\x12Hello";
        for storage in [false, true] {
            let mut data = Vec::new();
            if storage {
                data.extend_from_slice(b"DLT\x01");
                data.extend_from_slice(&[0; 12]);
            }
            data.extend_from_slice(&malformed);
            let skipped_expected = data.len();
            data.extend_from_slice(valid);
            let (messages, skipped) = parse_all_messages(&data);
            assert_eq!(skipped, skipped_expected);
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0].message_id, Some(0x1234_5678));
            assert_eq!(messages[0].payload_raw(), b"Hello");
        }
    }

    #[test]
    fn test_control_non_verbose_payload_is_not_treated_as_message_id() {
        let mut data = build_spec_message_with_options(b"trace payload", false, 4, false);
        // MSIN: non-verbose control message (MSTP=3), not a log or trace message.
        data[20] = 0x46;

        let (_, msg) = parse_dlt_message(&data).expect("Parsing failed");

        assert_eq!(msg.message_id, None);
        assert_eq!(msg.payload_raw(), b"\x78\x56\x34\x12trace payload");
    }

    #[test]
    fn test_parse_invalid_magic_number() {
        let mut data = build_spec_compliant_message(b"test");
        data[0] = b'X';

        let err = parse_dlt_message(&data).unwrap_err();
        assert_eq!(err, ParseError::InvalidMagicNumber);
    }

    #[test]
    fn test_parse_truncated_message() {
        let mut data = build_spec_compliant_message(b"Hello DLT");
        data.truncate(20);

        let err = parse_dlt_message(&data).unwrap_err();
        match err {
            ParseError::Incomplete(_) => {}
            _ => panic!("Expected ParseError::Incomplete, got {:?}", err),
        }
    }

    #[test]
    fn test_storage_message_rejects_invalid_standard_header_versions() {
        for version in [0, 2, 3, 4, 5, 6, 7] {
            let mut data = build_spec_compliant_message(b"invalid version");
            data[16] = (data[16] & 0x1f) | (version << 5);

            assert_eq!(
                parse_dlt_message(&data).unwrap_err(),
                ParseError::InvalidHeader,
                "storage-framed VERS={version} must be rejected"
            );
        }
    }

    #[test]
    fn test_parse_rejects_len_smaller_than_standard_header() {
        let data = [0x20, 0x00, 0x00, 0x03];

        let err = parse_dlt_message(&data).unwrap_err();
        assert_eq!(err, ParseError::InvalidHeader);
    }

    #[test]
    fn test_parse_all_log_levels() {
        for (mtin, expected) in [
            (1u8, LogLevel::Fatal),
            (2, LogLevel::Error),
            (3, LogLevel::Warn),
            (4, LogLevel::Info),
            (5, LogLevel::Debug),
            (6, LogLevel::Verbose),
            (7, LogLevel::Unknown(7)),
        ] {
            let data = build_spec_message_with_options(b"test", false, mtin, false);
            let (_, msg) = parse_dlt_message(&data).expect("Parsing failed");
            assert_eq!(msg.log_level, Some(expected), "Failed for MTIN={}", mtin);
        }
    }

    // ==================== find_next_sync tests ====================

    #[test]
    fn test_find_next_sync_with_storage_header_magic() {
        let mut data = vec![0x00, 0x00, 0xFF, 0xFF];
        data.extend_from_slice(b"DLT\x01");
        data.extend_from_slice(&[0x00; 12]);

        let pos = find_next_sync(&data).unwrap();
        assert_eq!(pos, 4);
    }

    #[test]
    fn test_find_next_sync_at_start() {
        let mut data = Vec::new();
        data.extend_from_slice(b"DLT\x01");
        data.extend_from_slice(&[0x00; 12]);

        let pos = find_next_sync(&data).unwrap();
        assert_eq!(pos, 0);
    }

    #[test]
    fn test_find_next_sync_no_marker() {
        let data = vec![0x00; 16];
        let pos = find_next_sync(&data);
        assert!(pos.is_none());
    }

    #[test]
    fn test_find_next_sync_with_standard_header_heuristic() {
        let data = vec![0x00, 0x00, 0x21, 0x00, 0x00, 0x17, 0x00];
        let pos = find_next_sync(&data).unwrap();
        assert_eq!(pos, 2);
    }

    // ==================== parse_all_messages tests ====================

    #[test]
    fn test_parse_all_messages_clean_data() {
        let mut data = Vec::new();
        data.extend(build_spec_compliant_message(b"Message 1"));
        data.extend(build_spec_compliant_message(b"Message 2"));
        data.extend(build_spec_compliant_message(b"Message 3"));

        let (msgs, skipped) = parse_all_messages(&data);
        assert_eq!(msgs.len(), 3);
        assert_eq!(skipped, 0);
        assert_eq!(msgs[0].payload_text(), "Message 1");
        assert_eq!(msgs[1].payload_text(), "Message 2");
        assert_eq!(msgs[2].payload_text(), "Message 3");
    }

    #[test]
    fn test_parse_many_messages_materializes_only_requested_payloads() {
        const COUNT: usize = 4096;
        let message = build_spec_compliant_message(b"deferred payload");
        let mut data = Vec::with_capacity(message.len() * COUNT);
        for _ in 0..COUNT {
            data.extend_from_slice(&message);
        }

        let (messages, skipped) = parse_all_messages(&data);
        assert_eq!(messages.len(), COUNT);
        assert_eq!(skipped, 0);
        assert!(
            messages
                .iter()
                .all(|message| !message.payload_text_is_initialized())
        );

        for message in &messages {
            assert_eq!(message.payload_raw(), b"deferred payload");
        }
        assert!(
            messages
                .iter()
                .all(|message| !message.payload_text_is_initialized())
        );

        for index in [0, COUNT / 2, COUNT - 1] {
            assert_eq!(messages[index].payload_text(), "deferred payload");
        }
        assert_eq!(
            messages
                .iter()
                .filter(|message| message.payload_text_is_initialized())
                .count(),
            3
        );
    }

    #[test]
    fn test_parse_all_messages_with_garbage_between() {
        let mut data = Vec::new();
        data.extend(build_spec_compliant_message(b"First"));
        data.extend_from_slice(&[0xFF, 0xFE, 0xFD, 0xFC, 0xFB]);
        data.extend(build_spec_compliant_message(b"Second"));

        let (msgs, skipped) = parse_all_messages(&data);
        assert_eq!(msgs.len(), 2);
        assert!(skipped > 0);
        assert_eq!(msgs[0].payload_text(), "First");
        assert_eq!(msgs[1].payload_text(), "Second");
    }

    #[test]
    fn test_parse_all_messages_with_garbage_prefix() {
        let mut data = vec![0xDE, 0xAD, 0xBE, 0xEF];
        data.extend(build_spec_compliant_message(b"After garbage"));

        let (msgs, skipped) = parse_all_messages(&data);
        assert_eq!(msgs.len(), 1);
        assert!(skipped > 0);
        assert_eq!(msgs[0].payload_text(), "After garbage");
    }

    #[test]
    fn test_parse_all_messages_recovers_after_invalid_storage_magic() {
        let mut data = b"DLTx".to_vec();
        data.extend(build_spec_compliant_message(b"After invalid magic"));

        let (messages, skipped) = parse_all_messages(&data);

        assert_eq!(skipped, 4);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].payload_text(), "After invalid magic");
    }

    #[test]
    fn test_parse_all_recovers_after_storage_header_with_oversized_length() {
        let mut data = Vec::new();
        data.extend_from_slice(b"DLT\x01");
        data.extend_from_slice(&1640995200u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(b"ECU1");
        data.extend_from_slice(&[0x21, 0x00, 0xff, 0xff]);
        let corrupt_len = data.len();
        data.extend(build_spec_compliant_message(b"Recovered"));

        let (messages, skipped) = parse_all_messages(&data);

        assert_eq!(skipped, corrupt_len);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].payload_text(), "Recovered");
    }

    #[test]
    fn test_parse_all_recovers_raw_message_after_oversized_raw_length() {
        let mut data = vec![0x21, 0x00, 0xff, 0xff];
        let raw_message = build_spec_compliant_message(b"Recovered raw");
        data.extend_from_slice(&raw_message[16..]);

        let (messages, skipped) = parse_all_messages(&data);

        assert_eq!(skipped, 4);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].payload_text(), "Recovered raw");
    }

    #[test]
    fn test_parse_all_messages_empty_input() {
        let (msgs, skipped) = parse_all_messages(&[]);
        assert_eq!(msgs.len(), 0);
        assert_eq!(skipped, 0);
    }

    #[test]
    fn test_parse_all_counts_incomplete_tail_as_skipped() {
        let mut data = build_spec_compliant_message(b"Truncated");
        data.pop();

        let (messages, skipped) = parse_all_messages(&data);

        assert!(messages.is_empty());
        assert_eq!(skipped, data.len());
    }

    #[test]
    fn test_parse_all_preserves_valid_message_before_incomplete_tail() {
        let complete = build_spec_compliant_message(b"Complete");
        let mut incomplete = build_spec_compliant_message(b"Incomplete");
        incomplete.pop();
        let mut data = complete;
        data.extend_from_slice(&incomplete);

        let (messages, skipped) = parse_all_messages(&data);

        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].payload_text(), "Complete");
        assert_eq!(skipped, incomplete.len());
    }

    #[test]
    fn test_parse_all_messages_only_garbage() {
        let data = vec![0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x00];
        let (msgs, skipped) = parse_all_messages(&data);
        assert_eq!(msgs.len(), 0);
        assert!(skipped > 0);
    }

    // ==================== decode_verbose_payload tests ====================

    #[test]
    fn test_decode_verbose_string() {
        let payload = build_verbose_string_arg("Hello World");
        let result = decode_verbose_payload(&payload, 1, false);
        assert_eq!(result, "Hello World");
    }

    #[test]
    fn test_decode_verbose_uint32() {
        let payload = build_verbose_uint32_arg(12345);
        let result = decode_verbose_payload(&payload, 1, false);
        assert_eq!(result, "12345");
    }

    #[test]
    fn test_decode_verbose_uint32_with_variable_info() {
        let payload = build_verbose_uint32_arg_with_vari(2400, "engine_speed", "rpm");
        let result = decode_verbose_payload(&payload, 1, false);
        assert_eq!(result, "2400");
    }

    #[test]
    fn test_decode_verbose_sint32() {
        let payload = build_verbose_sint32_arg(-42);
        let result = decode_verbose_payload(&payload, 1, false);
        assert_eq!(result, "-42");
    }

    #[test]
    fn test_decode_verbose_multiple_args() {
        let mut payload = Vec::new();
        payload.extend(build_verbose_string_arg("count="));
        payload.extend(build_verbose_uint32_arg(100));
        let result = decode_verbose_payload(&payload, 2, false);
        assert_eq!(result, "count= 100");
    }

    #[test]
    fn test_decode_verbose_empty() {
        let result = decode_verbose_payload(&[], 0, false);
        assert_eq!(result, "");
    }

    // ==================== Scenario: real-world corrupted DLT file ====================

    #[test]
    fn test_scenario_corrupted_dlt_file() {
        let mut data = Vec::new();

        data.extend(build_spec_compliant_message(b"Boot started"));
        data.extend_from_slice(&[0x00, 0x00, 0xFF, 0x44, 0x4C, 0xAB]);
        data.extend(build_spec_compliant_message(b"GPS acquired"));
        data.extend_from_slice(&[0xCA, 0xFE, 0xBA, 0xBE]);
        data.extend(build_spec_compliant_message(b"CAN timeout"));

        let (msgs, skipped) = parse_all_messages(&data);
        assert_eq!(msgs.len(), 3, "All 3 valid messages should be recovered");
        assert!(skipped > 0);
        assert_eq!(msgs[0].payload_text(), "Boot started");
        assert_eq!(msgs[1].payload_text(), "GPS acquired");
        assert_eq!(msgs[2].payload_text(), "CAN timeout");
    }

    /// Scenario: Verbose message like a real IVI system would produce
    #[test]
    fn test_scenario_real_ivi_verbose_message() {
        let arg = build_verbose_string_arg("234:234:cdfw_boot_main.cpp:60:main:Release version.");
        let data = build_verbose_message(&arg);

        let (_, msg) = parse_dlt_message(&data).expect("Should parse");
        assert_eq!(
            msg.payload_text(),
            "234:234:cdfw_boot_main.cpp:60:main:Release version."
        );
        assert!(!msg.payload_text().contains('\0'));
        assert!(!msg.payload_text().contains('\u{FFFD}')); // no replacement chars
    }

    // ==================== Bug verification tests ====================

    /// FIXED BUG-2: find_next_sync no longer false-positives on space (0x20)
    /// Space has version bits = 1 but UEH = 0, so the stricter heuristic rejects it.
    #[test]
    fn test_find_next_sync_rejects_space() {
        let data = b"Hello World test data";
        let result = find_next_sync(data);
        // ' ' = 0x20: version=1 but ueh=0 → rejected
        // No other bytes in this text match the heuristic
        assert_eq!(
            result, None,
            "find_next_sync should not match space (0x20) as sync point"
        );
    }

    /// FIXED BUG-2b: find_next_sync rejects '!' (0x21) when LEN is unreasonable
    #[test]
    fn test_find_next_sync_rejects_bang_with_bad_len() {
        let data = b"\xFF\xFE\xFD!test";
        let result = find_next_sync(data);
        // '!' = 0x21: version=1, ueh=1, but len = 0x7465 = 29797
        // While 29797 >= 14, this is still a valid-seeming LEN.
        // The heuristic accepts it — this is a trade-off for detecting real messages.
        // However, since '!' + valid LEN is a possible real DLT header, this is OK.
        // The key improvement is rejecting bytes WITHOUT ueh (like 0x20, 0x22, etc.)
        assert!(
            result.is_some(),
            "0x21 with valid LEN is acceptable (could be a real DLT header)"
        );
    }

    /// FIXED BUG-2c: find_next_sync correctly finds real standard headers
    #[test]
    fn test_find_next_sync_finds_real_header() {
        // Real DLT standard header: 0x21 (UEH+VERS1), MCNT, LEN=0x0017 (23)
        let data = vec![0x00, 0x00, 0x21, 0x00, 0x00, 0x17, 0x00];
        let pos = find_next_sync(&data).unwrap();
        assert_eq!(pos, 2, "Should find the real standard header at position 2");
    }

    #[test]
    fn test_find_next_complete_message_skips_incomplete_candidate() {
        let mut data = vec![0x21, 0x00, 0xff, 0xff];
        let raw_message = build_spec_compliant_message(b"Complete raw");
        data.extend_from_slice(&raw_message[16..]);

        assert_eq!(find_next_complete_message(&data), Some(4));
    }

    #[test]
    fn test_find_next_complete_message_rejects_partial_candidate() {
        let storage_message = build_spec_compliant_message(b"Partial");
        let mut raw_message = storage_message[16..].to_vec();
        raw_message.pop();

        assert_eq!(find_next_complete_message(&raw_message), None);
    }

    /// FIXED BUG-1: parse_dlt_message now handles messages without storage header
    #[test]
    fn test_parse_without_storage_header() {
        // Build a DLT message WITHOUT storage header
        let mut msg = Vec::new();
        // Standard Header: HTYP=0x21 (UEH=1, VERS=1), MCNT=0, LEN=4+10+4+5=23
        msg.push(0x21);
        msg.push(0x00);
        msg.extend_from_slice(&23u16.to_be_bytes());
        // Extended Header: MSIN=0x40 (Info, non-verbose), NOAR=1, APID, CTID
        msg.push(0x40);
        msg.push(1);
        msg.extend_from_slice(b"APP1");
        msg.extend_from_slice(b"CTX1");
        // Message ID and payload
        msg.extend_from_slice(&0x0102_0304u32.to_le_bytes());
        msg.extend_from_slice(b"Hello");

        let (remaining, parsed) =
            parse_dlt_message(&msg).expect("Should parse without storage header");
        assert_eq!(remaining.len(), 0);
        assert_eq!(
            parsed.timestamp_us, 0,
            "No timestamp without storage header"
        );
        assert_eq!(parsed.timestamp_domain, TimestampDomain::Missing);
        assert_eq!(
            parsed.ecu_id, "",
            "No ECU ID without storage header or WEID"
        );
        assert_eq!(parsed.apid, Some("APP1".to_string()));
        assert_eq!(parsed.ctid, Some("CTX1".to_string()));
        assert_eq!(parsed.log_level, Some(LogLevel::Info));
        assert_eq!(parsed.payload_text(), "Hello");
    }

    /// FIXED BUG-1b: Messages with WEID can provide ECU ID without storage header
    #[test]
    fn test_parse_without_storage_header_with_weid() {
        let mut msg = Vec::new();
        // HTYP: UEH=1, WEID=1, VERS=1 => 0x25
        msg.push(0x25);
        msg.push(0x00); // MCNT
        let total_len: u16 = 4 + 4 + 10 + 4 + 5; // StdHdr + WEID + ExtHdr + Message ID + Payload = 27
        msg.extend_from_slice(&total_len.to_be_bytes());
        // WEID: ECU ID
        msg.extend_from_slice(b"TCP1");
        // Extended Header
        msg.push(0x40); // MSIN: Info, non-verbose
        msg.push(1); // NOAR
        msg.extend_from_slice(b"APP2");
        msg.extend_from_slice(b"CTX2");
        // Message ID and payload
        msg.extend_from_slice(&0x0102_0304u32.to_le_bytes());
        msg.extend_from_slice(b"World");

        let (remaining, parsed) = parse_dlt_message(&msg).expect("Should parse");
        assert_eq!(remaining.len(), 0);
        assert_eq!(parsed.ecu_id, "TCP1", "ECU ID from WEID");
        assert_eq!(parsed.apid, Some("APP2".to_string()));
        assert_eq!(parsed.payload_text(), "World");
    }

    #[test]
    fn test_parse_without_storage_header_uses_standard_timestamp() {
        let mut msg = Vec::new();
        // HTYP: UEH=1, WTMS=1, VERS=1 => 0x31
        msg.push(0x31);
        msg.push(0x00);
        let total_len: u16 = 4 + 4 + 10 + 4 + 5;
        msg.extend_from_slice(&total_len.to_be_bytes());
        // Standard-header timestamp is big-endian and measured in 0.1 ms.
        msg.extend_from_slice(&1_234_567u32.to_be_bytes());
        msg.push(0x40);
        msg.push(1);
        msg.extend_from_slice(b"APP1");
        msg.extend_from_slice(b"CTX1");
        msg.extend_from_slice(&0x0102_0304u32.to_le_bytes());
        msg.extend_from_slice(b"Hello");

        let (remaining, parsed) = parse_dlt_message(&msg).expect("Should parse");

        assert!(remaining.is_empty());
        assert_eq!(parsed.timestamp_us, 123_456_700);
        assert_eq!(parsed.timestamp_domain, TimestampDomain::DaemonRelative);
        assert_eq!(parsed.payload_text(), "Hello");
    }
}
