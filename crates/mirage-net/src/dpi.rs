//! DPI bypass: a TCP relay that fragments the TLS ClientHello.
//!
//! Many middleboxes only inspect the first TCP segment. [`TlsSplitter`] parses
//! the real TLS record and handshake headers to locate the SNI extension, then
//! splits the ClientHello into several writes: a configurable split offset, a
//! configurable fragment size, and optionally the SNI extension isolated in its
//! own segment.

use std::net::SocketAddr;
use std::ops::Range;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const TLS_HANDSHAKE: u8 = 0x16;
const CLIENT_HELLO: u8 = 0x01;
const EXT_SERVER_NAME: u16 = 0x0000;

/// Where the SNI name lives inside a ClientHello buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SniLocation {
    /// Offset of the first byte of the SNI extension header (type field).
    pub extension_start: usize,
    /// Offset of the first byte of the hostname.
    pub name_start: usize,
    /// Offset one past the last byte of the hostname.
    pub name_end: usize,
    /// Offset one past the end of the ClientHello handshake message.
    pub hello_end: usize,
}

fn be16(buf: &[u8], off: usize) -> Result<u16, String> {
    let slice = buf
        .get(off..off + 2)
        .ok_or_else(|| "truncated u16".to_string())?;
    Ok(u16::from_be_bytes([slice[0], slice[1]]))
}

fn be24(buf: &[u8], off: usize) -> Result<usize, String> {
    let slice = buf
        .get(off..off + 3)
        .ok_or_else(|| "truncated u24".to_string())?;
    Ok(((slice[0] as usize) << 16) | ((slice[1] as usize) << 8) | slice[2] as usize)
}

/// Parse the TLS record and ClientHello to find the SNI hostname.
pub fn find_sni(buf: &[u8]) -> Result<SniLocation, String> {
    if buf.len() < 5 {
        return Err("buffer shorter than a TLS record header".into());
    }
    if buf[0] != TLS_HANDSHAKE {
        return Err(format!("not a TLS handshake record (type {:#04x})", buf[0]));
    }
    let record_len = be16(buf, 3)? as usize;
    let record_end = 5 + record_len;
    if buf.len() < record_end {
        return Err("TLS record truncated".into());
    }
    if buf[5] != CLIENT_HELLO {
        return Err(format!("not a ClientHello (type {:#04x})", buf[5]));
    }
    let hello_len = be24(buf, 6)?;
    let hello_end = 9 + hello_len;
    if hello_end > record_end {
        return Err("ClientHello length exceeds record".into());
    }

    let mut off = 9;
    off += 2; // legacy_version
    off += 32; // random
    let session_len = *buf.get(off).ok_or("truncated session id")? as usize;
    off += 1 + session_len;
    let suites_len = be16(buf, off)? as usize;
    off += 2 + suites_len;
    let compression_len = *buf.get(off).ok_or("truncated compression")? as usize;
    off += 1 + compression_len;
    let extensions_len = be16(buf, off)? as usize;
    off += 2;
    let extensions_end = off + extensions_len;
    if extensions_end > hello_end {
        return Err("extensions exceed ClientHello".into());
    }

    while off + 4 <= extensions_end {
        let ext_type = be16(buf, off)?;
        let ext_len = be16(buf, off + 2)? as usize;
        let data_start = off + 4;
        let data_end = data_start + ext_len;
        if data_end > extensions_end {
            return Err("extension exceeds extensions block".into());
        }
        if ext_type == EXT_SERVER_NAME {
            let list_len = be16(buf, data_start)? as usize;
            let mut p = data_start + 2;
            let list_end = p + list_len;
            if list_end > data_end {
                return Err("server_name list truncated".into());
            }
            while p + 3 <= list_end {
                let name_type = buf[p];
                let name_len = be16(buf, p + 1)? as usize;
                let name_start = p + 3;
                let name_end = name_start + name_len;
                if name_end > list_end {
                    return Err("server_name entry truncated".into());
                }
                if name_type == 0 {
                    return Ok(SniLocation {
                        extension_start: off,
                        name_start,
                        name_end,
                        hello_end,
                    });
                }
                p = name_end;
            }
            return Err("server_name extension has no host_name entry".into());
        }
        off = data_end;
    }
    Err("ClientHello has no SNI extension".into())
}

/// Split `0..len` into segments: one ending at `split_offset`, then chunks of
/// `fragment_size`. The result always covers the whole buffer exactly once.
#[must_use]
pub fn plan_segments(len: usize, split_offset: usize, fragment_size: usize) -> Vec<Range<usize>> {
    let fragment_size = fragment_size.max(1);
    let mut out = Vec::new();
    let split = split_offset.min(len);
    if split > 0 {
        out.push(0..split);
    }
    let mut cursor = split;
    while cursor < len {
        let end = (cursor + fragment_size).min(len);
        out.push(cursor..end);
        cursor = end;
    }
    if out.is_empty() {
        out.push(0..0);
    }
    out
}

/// Configuration for ClientHello fragmentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TlsSplitter {
    /// Bytes per segment after the initial split.
    pub fragment_size: usize,
    /// Offset of the first split.
    pub split_offset: usize,
    /// Send the SNI extension in its own segment.
    pub rewrite_sni: bool,
}

impl Default for TlsSplitter {
    fn default() -> Self {
        Self {
            fragment_size: 64,
            split_offset: 1,
            rewrite_sni: true,
        }
    }
}

impl TlsSplitter {
    /// Compute the segments for a buffer. If the buffer is not a ClientHello
    /// the plain split plan is used.
    #[must_use]
    pub fn plan(&self, buf: &[u8]) -> Vec<Range<usize>> {
        if self.rewrite_sni {
            if let Ok(sni) = find_sni(buf) {
                let mut out = Vec::new();
                let mut cursor = 0;
                for end in [sni.extension_start, sni.name_end, buf.len()] {
                    if end > cursor {
                        out.push(cursor..end);
                        cursor = end;
                    }
                }
                if out.is_empty() {
                    out.push(0..buf.len());
                }
                return out;
            }
        }
        plan_segments(buf.len(), self.split_offset, self.fragment_size)
    }
}

/// A running DPI-bypass relay.
pub struct DpiRelay {
    addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl DpiRelay {
    /// Local address clients should connect to.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }
}

impl Drop for DpiRelay {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        self.task.abort();
    }
}

/// Start a relay that listens on `bind` and forwards to `upstream`, splitting
/// the first ClientHello it sees.
pub async fn start(
    bind: SocketAddr,
    upstream: SocketAddr,
    splitter: TlsSplitter,
) -> std::io::Result<DpiRelay> {
    let listener = TcpListener::bind(bind).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                accepted = listener.accept() => {
                    let Ok((client, _)) = accepted else { continue };
                    tokio::spawn(async move {
                        if let Err(e) = relay_one(client, upstream, splitter).await {
                            tracing::debug!(error = %e, "dpi relay connection ended");
                        }
                    });
                }
            }
        }
    });
    Ok(DpiRelay {
        addr,
        shutdown: Some(shutdown_tx),
        task,
    })
}

async fn relay_one(
    mut client: TcpStream,
    upstream: SocketAddr,
    splitter: TlsSplitter,
) -> std::io::Result<()> {
    let mut server = TcpStream::connect(upstream).await?;
    client.set_nodelay(true).ok();
    server.set_nodelay(true).ok();
    relay_split(&mut client, &mut server, splitter).await
}

/// Read the first payload from `client`, write it to `remote` in fragments,
/// then splice the two streams together.
pub async fn relay_split<A, B>(
    client: &mut A,
    remote: &mut B,
    splitter: TlsSplitter,
) -> std::io::Result<()>
where
    A: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    B: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut first = vec![0u8; 16 * 1024];
    let n = client.read(&mut first).await?;
    first.truncate(n);
    if n == 0 {
        return Ok(());
    }
    for range in splitter.plan(&first) {
        if range.is_empty() {
            continue;
        }
        remote.write_all(&first[range]).await?;
        remote.flush().await?;
        // A tiny pause makes the segments land in separate TCP packets even
        // when Nagle is disabled on a fast path.
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    tokio::io::copy_bidirectional(client, remote).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a minimal but structurally valid ClientHello with an SNI.
    fn client_hello(host: &str) -> Vec<u8> {
        let mut ext = Vec::new();
        // server_name extension
        let mut sni_data = Vec::new();
        sni_data.extend_from_slice(&((host.len() + 3) as u16).to_be_bytes());
        sni_data.push(0);
        sni_data.extend_from_slice(&(host.len() as u16).to_be_bytes());
        sni_data.extend_from_slice(host.as_bytes());
        ext.extend_from_slice(&EXT_SERVER_NAME.to_be_bytes());
        ext.extend_from_slice(&(sni_data.len() as u16).to_be_bytes());
        ext.extend_from_slice(&sni_data);
        // supported_versions extension (padding so SNI is not last)
        ext.extend_from_slice(&0x002bu16.to_be_bytes());
        ext.extend_from_slice(&3u16.to_be_bytes());
        ext.extend_from_slice(&[0x02, 0x03, 0x04]);

        let mut body = Vec::new();
        body.extend_from_slice(&[0x03, 0x03]); // legacy version
        body.extend_from_slice(&[0x11; 32]); // random
        body.push(0); // session id
        body.extend_from_slice(&2u16.to_be_bytes()); // cipher suites
        body.extend_from_slice(&[0x13, 0x01]);
        body.push(1); // compression methods
        body.push(0);
        body.extend_from_slice(&(ext.len() as u16).to_be_bytes());
        body.extend_from_slice(&ext);

        let mut handshake = Vec::new();
        handshake.push(CLIENT_HELLO);
        let len = body.len();
        handshake.extend_from_slice(&[(len >> 16) as u8, (len >> 8) as u8, len as u8]);
        handshake.extend_from_slice(&body);

        let mut record = Vec::new();
        record.push(TLS_HANDSHAKE);
        record.extend_from_slice(&[0x03, 0x01]);
        record.extend_from_slice(&(handshake.len() as u16).to_be_bytes());
        record.extend_from_slice(&handshake);
        record
    }

    #[test]
    fn finds_sni_offsets() {
        let hello = client_hello("example.com");
        let loc = find_sni(&hello).unwrap();
        assert_eq!(&hello[loc.name_start..loc.name_end], b"example.com");
        assert_eq!(loc.hello_end, hello.len());
        assert!(loc.extension_start < loc.name_start);
    }

    #[test]
    fn rejects_non_tls() {
        assert!(find_sni(b"GET / HTTP/1.1\r\n").is_err());
        assert!(find_sni(&[0x16, 0x03, 0x01, 0x00]).is_err());
    }

    #[test]
    fn rejects_hello_without_sni() {
        let mut hello = client_hello("example.com");
        // Corrupt the extension type so it is no longer server_name.
        let loc = find_sni(&hello).unwrap();
        hello[loc.extension_start] = 0x00;
        hello[loc.extension_start + 1] = 0x0a;
        assert!(find_sni(&hello).is_err());
    }

    #[test]
    fn segment_plan_covers_buffer() {
        let plan = plan_segments(200, 1, 64);
        assert_eq!(plan.first().unwrap().start, 0);
        assert_eq!(plan.last().unwrap().end, 200);
        for pair in plan.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
        assert!(plan.iter().all(|r| r.end > r.start));
    }

    #[test]
    fn segment_plan_handles_tiny_buffers() {
        assert_eq!(plan_segments(0, 0, 64), vec![0..0]);
        assert_eq!(plan_segments(1, 5, 64), vec![0..1]);
    }

    #[test]
    fn rewrite_sni_isolates_extension() {
        let hello = client_hello("example.com");
        let loc = find_sni(&hello).unwrap();
        let splitter = TlsSplitter {
            fragment_size: 64,
            split_offset: 1,
            rewrite_sni: true,
        };
        let plan = splitter.plan(&hello);
        assert!(plan.iter().any(|r| r.start == loc.extension_start));
        assert!(plan.iter().any(|r| r.end == loc.name_end));
        assert_eq!(plan.last().unwrap().end, hello.len());
    }

    #[test]
    fn non_tls_falls_back_to_plain_split() {
        let splitter = TlsSplitter {
            fragment_size: 4,
            split_offset: 2,
            rewrite_sni: true,
        };
        let plan = splitter.plan(b"GET / HTTP/1.1\r\n");
        assert_eq!(plan[0], 0..2);
        assert_eq!(plan.last().unwrap().end, 16);
    }
}
