//! Vintage Story 1.22.7 TCP framing.
//!
//! A frame is a 4-byte **big-endian** signed integer followed by a payload.
//! If the high bit of the integer is set, the payload is a zstd frame;
//! otherwise it is a raw protobuf message. The low 31 bits are the payload
//! length. See `docs/protocol/wire-format.md`.

use std::io;

use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Maximum incoming frame size before player identification.
pub const INITIAL_MAX_PACKET: usize = 5_000;

/// Maximum incoming frame size after identification for non-creative clients.
pub const DEFAULT_MAX_PACKET: usize = 1_000_000;

/// Packets larger than this are compressed when compression is enabled.
pub const COMPRESSION_THRESHOLD: usize = 1_460;

/// zstd level used by `CompressionZSTD.ZSTDCompressionLevel`.
pub const ZSTD_LEVEL: i32 = -3;

#[derive(Debug, Error)]
pub enum WireError {
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),

    #[error("frame length {len} exceeds limit {max}")]
    TooLarge { len: usize, max: usize },

    #[error("decompressed frame length {len} exceeds limit {max}")]
    DecompressedTooLarge { len: usize, max: usize },

    #[error("invalid frame length {0}")]
    InvalidLength(i32),

    #[error("zstd error: {0}")]
    Zstd(String),
}

/// A decoded frame. `payload` is always the decompressed protobuf message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Whether the wire frame had the compression bit set.
    pub compressed: bool,
    /// Length of the payload as it appeared on the wire.
    pub wire_len: usize,
    /// Decompressed protobuf payload.
    pub payload: Vec<u8>,
}

/// Encode a frame, including the 4-byte big-endian header.
///
/// Compression is applied when `compress` is true, the packet is larger than
/// [`COMPRESSION_THRESHOLD`], and the compressed payload is actually smaller.
/// The official server does not check the latter, but avoiding expansion is
/// harmless because the client always accepts either form.
pub fn encode_frame(
    payload: &[u8],
    compress: bool,
    threshold: usize,
) -> Result<Vec<u8>, WireError> {
    if payload.len() > i32::MAX as usize {
        return Err(WireError::TooLarge {
            len: payload.len(),
            max: i32::MAX as usize,
        });
    }

    let use_compression = compress && payload.len() > threshold;
    let body = if use_compression {
        let compressed = zstd::bulk::compress(payload, ZSTD_LEVEL)
            .map_err(|e| WireError::Zstd(e.to_string()))?;
        if compressed.len() < payload.len() {
            compressed
        } else {
            payload.to_vec()
        }
    } else {
        payload.to_vec()
    };

    let compressed = use_compression && body.len() < payload.len();
    let mut signed = body.len() as i32;
    if compressed {
        signed |= i32::MIN;
    }

    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&signed.to_be_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Read one frame from an async reader.
///
/// Returns `Ok(None)` for a clean EOF before a header. `max_wire` limits the
/// declared payload length (compressed size for compressed frames).
/// `max_decompressed` limits the result of zstd decompression.
pub async fn read_frame<R>(
    reader: &mut R,
    max_wire: usize,
    max_decompressed: usize,
) -> Result<Option<Frame>, WireError>
where
    R: AsyncRead + Unpin,
{
    let mut header = [0u8; 4];
    let first = reader.read(&mut header[..1]).await?;
    if first == 0 {
        return Ok(None);
    }
    reader.read_exact(&mut header[1..]).await?;

    let signed = i32::from_be_bytes(header);
    let compressed = signed < 0;
    let len = (signed & 0x7fff_ffff) as usize;
    if len > max_wire {
        return Err(WireError::TooLarge { len, max: max_wire });
    }
    if len == 0 {
        return Ok(Some(Frame {
            compressed,
            wire_len: 0,
            payload: Vec::new(),
        }));
    }

    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;

    let payload = if compressed {
        let payload = zstd::stream::decode_all(body.as_slice())
            .map_err(|e| WireError::Zstd(e.to_string()))?;
        if payload.len() > max_decompressed {
            return Err(WireError::DecompressedTooLarge {
                len: payload.len(),
                max: max_decompressed,
            });
        }
        payload
    } else {
        body
    };

    Ok(Some(Frame {
        compressed,
        wire_len: len,
        payload,
    }))
}

/// Write one frame, compressing when requested and above the threshold.
pub async fn write_frame<W>(
    writer: &mut W,
    payload: &[u8],
    compress: bool,
    threshold: usize,
) -> Result<usize, WireError>
where
    W: AsyncWrite + Unpin,
{
    let frame = encode_frame(payload, compress, threshold)?;
    writer.write_all(&frame).await?;
    writer.flush().await?;
    Ok(frame.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_is_big_endian_and_compression_bit_is_high_bit() {
        let frame = encode_frame(&[1, 2, 3], false, COMPRESSION_THRESHOLD).unwrap();
        assert_eq!(&frame[..4], &[0, 0, 0, 3]);

        let frame = encode_frame(&[0u8; 2000], true, COMPRESSION_THRESHOLD).unwrap();
        assert!(frame[0] & 0x80 != 0);
        let signed = i32::from_be_bytes(frame[..4].try_into().unwrap());
        assert!(signed < 0);
        assert_eq!((signed & 0x7fff_ffff) as usize, frame.len() - 4);
    }

    #[tokio::test]
    async fn round_trip_uncompressed() {
        let payload = b"hello vintage story";
        let encoded = encode_frame(payload, false, COMPRESSION_THRESHOLD).unwrap();
        let mut reader = encoded.as_slice();
        let frame = read_frame(&mut reader, INITIAL_MAX_PACKET, 1 << 20)
            .await
            .unwrap()
            .unwrap();
        assert!(!frame.compressed);
        assert_eq!(frame.payload, payload);
    }

    #[tokio::test]
    async fn round_trip_compressed() {
        let payload = vec![0x42u8; 10_000];
        let encoded = encode_frame(&payload, true, COMPRESSION_THRESHOLD).unwrap();
        let mut reader = encoded.as_slice();
        let frame = read_frame(&mut reader, DEFAULT_MAX_PACKET, 1 << 20)
            .await
            .unwrap()
            .unwrap();
        assert!(frame.compressed);
        assert_eq!(frame.payload, payload);
    }

    #[tokio::test]
    async fn rejects_oversized_frame() {
        let payload = vec![0u8; 6000];
        let encoded = encode_frame(&payload, false, COMPRESSION_THRESHOLD).unwrap();
        let mut reader = encoded.as_slice();
        let err = read_frame(&mut reader, INITIAL_MAX_PACKET, 1 << 20)
            .await
            .unwrap_err();
        assert!(matches!(err, WireError::TooLarge { .. }));
    }

    #[tokio::test]
    async fn clean_eof_is_none() {
        let mut reader: &[u8] = &[];
        assert!(read_frame(&mut reader, INITIAL_MAX_PACKET, 1 << 20)
            .await
            .unwrap()
            .is_none());
    }
}
