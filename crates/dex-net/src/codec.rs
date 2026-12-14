//! The wire format of one request and its acknowledgement: a 4-byte big-endian length, then the bytes. The reply
//! is an empty message. Sizes are limited so a peer cannot make us allocate more than we agreed to.

use futures::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use libp2p::request_response::Codec;
use std::io;

/// A swap message is at most 64 KiB (docs/protocol.md); a little room for the envelope.
pub const MAX_REQUEST: usize = 66 * 1024;

/// Request and response are both byte strings with their own size limits.
#[derive(Clone)]
pub struct SwapCodec {
    pub max_request: usize,
    pub max_response: usize,
}

impl SwapCodec {
    /// Swap messages: up to 64 KiB (docs/protocol.md), answered by an empty acknowledgement.
    pub fn swap() -> Self {
        SwapCodec { max_request: MAX_REQUEST, max_response: 0 }
    }

    /// Order-book requests and snapshots.
    pub fn book() -> Self {
        SwapCodec { max_request: 64 * 1024, max_response: 512 * 1024 }
    }
}

async fn read_frame<T>(io: &mut T, max: usize) -> io::Result<Vec<u8>>
    where
        T: AsyncRead + Unpin + Send,
    {
    let mut len = [0u8; 4];
    io.read_exact(&mut len).await?;
    let len = u32::from_be_bytes(len) as usize;
    if len > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
    }
    let mut buf = vec![0u8; len];
    io.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn write_frame<T>(io: &mut T, data: &[u8]) -> io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
    io.write_all(&(data.len() as u32).to_be_bytes()).await?;
    io.write_all(data).await?;
    io.close().await
}

impl Codec for SwapCodec {
    type Protocol = String;
    type Request = Vec<u8>;
    type Response = Vec<u8>;

    async fn read_request<T>(&mut self, _: &String, io: &mut T) -> io::Result<Vec<u8>>
    where
        T: AsyncRead + Unpin + Send,
    {
        read_frame(io, self.max_request).await
    }

    async fn read_response<T>(&mut self, _: &String, io: &mut T) -> io::Result<Vec<u8>>
    where
        T: AsyncRead + Unpin + Send,
    {
        read_frame(io, self.max_response).await
    }

    async fn write_request<T>(&mut self, _: &String, io: &mut T, req: Vec<u8>) -> io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        if req.len() > self.max_request {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "message too large"));
        }
        write_frame(io, &req).await
    }

    async fn write_response<T>(&mut self, _: &String, io: &mut T, res: Vec<u8>) -> io::Result<()>
    where
        T: AsyncWrite + Unpin + Send,
    {
        if res.len() > self.max_response {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "response too large"));
        }
        write_frame(io, &res).await
    }
}
