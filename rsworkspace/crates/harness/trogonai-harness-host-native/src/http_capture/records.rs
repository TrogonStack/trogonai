use std::io::{self, BufRead};

use super::constants::SCHEMA_VERSION;
use super::schema::{Event, Record};

pub(super) fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(super) fn read_records(reader: impl BufRead) -> io::Result<Vec<Record>> {
    let mut records = Vec::new();
    for (index, line) in reader.lines().enumerate() {
        let record: Record = serde_json::from_str(&line?).map_err(io::Error::other)?;
        if record.schema_version != SCHEMA_VERSION || record.transport != "http" {
            return Err(invalid("unsupported HTTP capture schema or transport"));
        }
        if record.sequence != index as u64 + 1 || record.request_index == 0 {
            return Err(invalid("invalid HTTP capture sequence or request index"));
        }
        let direction = if matches!(record.event, Event::Request { .. }) {
            "outbound"
        } else {
            "inbound"
        };
        if record.direction != direction || record.payload_bytes != record.event.payload_bytes()? {
            return Err(invalid("invalid capture direction or payload length"));
        }
        if let Event::Request {
            method,
            body_present,
            payload,
            ..
        } = &record.event
        {
            if !matches!(method.as_str(), "GET" | "POST" | "PUT" | "DELETE") {
                return Err(invalid("unsupported HTTP method"));
            }
            if !body_present && !payload.bytes()?.is_empty() {
                return Err(invalid("absent request body has a payload"));
            }
        }
        records.push(record);
    }
    Ok(records)
}
