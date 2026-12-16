//! Synchronous bounded stdio JSON-RPC 2.0 transport for [`McpRouter`].

use crate::router::{JSONRPC_INVALID_REQUEST, JsonRpcResponse, McpRouter};
use agent_session_schema::{Error, ErrorKind};
use serde_json::Value;
use std::io::{self, BufRead, BufReader, BufWriter, Write};

/// Runs the synchronous line-delimited MCP JSON-RPC loop over arbitrary buffered streams.
///
/// Enforces [`ResourceLimits::max_frame_bytes`](agent_session_schema::ResourceLimits::max_frame_bytes)
/// before allocating large buffers and omits output for valid JSON-RPC notifications.
pub fn serve_reader_writer<R: BufRead, W: Write>(
    router: &McpRouter,
    mut reader: R,
    mut writer: W,
) -> Result<(), Error> {
    let max_frame = router.config().limits.max_frame_bytes;
    let mut buf: Vec<u8> = Vec::with_capacity(4096);

    loop {
        buf.clear();
        let bytes_read = read_line_bounded(&mut reader, &mut buf, max_frame)?;
        if bytes_read == 0 {
            break;
        }
        if bytes_read > max_frame {
            let err_resp = JsonRpcResponse {
                jsonrpc: "2.0".to_owned(),
                id: Value::Null,
                result: None,
                error: Some(crate::router::JsonRpcError {
                    code: JSONRPC_INVALID_REQUEST,
                    message: format!("incoming MCP frame exceeded max_frame_bytes ({max_frame})"),
                    data: None,
                }),
            };
            write_response_line(&mut writer, &err_resp)?;
            continue;
        }

        let line = String::from_utf8_lossy(&buf);
        if let Some(response) = router.handle_line(&line) {
            write_response_line(&mut writer, &response)?;
        }
    }

    Ok(())
}

/// Runs the synchronous line-delimited MCP JSON-RPC server on standard input and output.
pub fn serve_stdio(router: &McpRouter) -> Result<(), Error> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let reader = BufReader::new(stdin.lock());
    let writer = BufWriter::new(stdout.lock());
    serve_reader_writer(router, reader, writer)
}

fn write_response_line<W: Write>(writer: &mut W, response: &JsonRpcResponse) -> Result<(), Error> {
    let serialized = serde_json::to_string(response).map_err(|err| {
        Error::codec(
            "MCP_RESPONSE_SERIALIZE_FAILED",
            format!("failed to serialize MCP JSON-RPC response: {err}"),
        )
    })?;
    writer.write_all(serialized.as_bytes()).map_err(|err| {
        Error::new(
            ErrorKind::IoError,
            "MCP_STDOUT_WRITE_FAILED",
            format!("failed to write MCP response: {err}"),
        )
    })?;
    writer.write_all(b"\n").map_err(|err| {
        Error::new(
            ErrorKind::IoError,
            "MCP_STDOUT_WRITE_FAILED",
            format!("failed to write MCP newline: {err}"),
        )
    })?;
    writer.flush().map_err(|err| {
        Error::new(
            ErrorKind::IoError,
            "MCP_STDOUT_FLUSH_FAILED",
            format!("failed to flush MCP stdout: {err}"),
        )
    })
}

fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
) -> Result<usize, Error> {
    let mut total: usize = 0;
    loop {
        let available = reader.fill_buf().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MCP_STDIN_READ_FAILED",
                format!("failed reading MCP stdio input: {err}"),
            )
        })?;
        if available.is_empty() {
            return Ok(total);
        }

        if let Some(newline_pos) = available.iter().position(|&b| b == b'\n') {
            let take = newline_pos + 1;
            total = total.saturating_add(take);
            if total <= max_bytes {
                out.extend_from_slice(&available[..take]);
            }
            reader.consume(take);
            return Ok(total);
        }

        let len = available.len();
        total = total.saturating_add(len);
        if total <= max_bytes {
            out.extend_from_slice(available);
        }
        reader.consume(len);
    }
}
