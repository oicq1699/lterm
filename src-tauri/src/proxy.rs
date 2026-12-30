//! 动态端口转发（等效 ssh -D）：本机监听端口，把连上来的 SOCKS5 / HTTP 代理请求
//! 经当前 SSH 会话的 direct-tcpip 通道送到请求指定的目标地址。
use crate::session::LtermHandler;
use russh::client;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_HTTP_HEADER: usize = 64 * 1024;

/// 一条本地连接：首字节 0x05 走 SOCKS5，否则按 HTTP 代理处理。
pub async fn serve(mut tcp: TcpStream, handle: Arc<client::Handle<LtermHandler>>) {
    let mut first = [0u8; 1];
    if tcp.read_exact(&mut first).await.is_err() {
        return;
    }
    let res = if first[0] == 0x05 {
        socks5(tcp, handle).await
    } else {
        http_proxy(tcp, first[0], handle).await
    };
    if let Err(e) = res {
        eprintln!("[proxy] {e}");
    }
}

async fn open_remote(
    handle: &Arc<client::Handle<LtermHandler>>,
    host: &str,
    port: u16,
) -> Result<russh::ChannelStream<russh::client::Msg>, String> {
    let ch = handle
        .channel_open_direct_tcpip(host, port as u32, "127.0.0.1", 0)
        .await
        .map_err(|e| format!("连接到 {host}:{port} 失败: {e}"))?;
    Ok(ch.into_stream())
}

/// 双向转发并传播半关闭：否则 SSE / close 结束的响应会让客户端一直等
async fn relay<S>(tcp: TcpStream, remote: S, prefix: &[u8]) -> Result<(), String>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut sr, mut sw) = tokio::io::split(remote);
    let (mut tr, mut tw) = tcp.into_split();
    if !prefix.is_empty() {
        sw.write_all(prefix)
            .await
            .map_err(|e| format!("写入远端失败: {e}"))?;
    }
    let c2s = async move {
        let _ = tokio::io::copy(&mut tr, &mut sw).await;
        let _ = sw.shutdown().await;
    };
    let s2c = async move {
        let _ = tokio::io::copy(&mut sr, &mut tw).await;
        let _ = tw.shutdown().await;
    };
    tokio::join!(c2s, s2c);
    Ok(())
}

async fn socks5(mut tcp: TcpStream, handle: Arc<client::Handle<LtermHandler>>) -> Result<(), String> {
    let mut nm = [0u8; 1];
    tcp.read_exact(&mut nm).await.map_err(|e| format!("读取握手失败: {e}"))?;
    let mut methods = vec![0u8; nm[0] as usize];
    tcp.read_exact(&mut methods).await.map_err(|e| format!("读取握手失败: {e}"))?;
    if !methods.contains(&0x00) {
        let _ = tcp.write_all(&[0x05, 0xff]).await;
        return Err("客户端不支持无认证方式".into());
    }
    tcp.write_all(&[0x05, 0x00]).await.map_err(|e| e.to_string())?;

    let mut hdr = [0u8; 4];
    tcp.read_exact(&mut hdr).await.map_err(|e| format!("读取请求失败: {e}"))?;
    if hdr[0] != 0x05 {
        return Err("SOCKS 版本不符".into());
    }
    let cmd = hdr[1];
    let host = match hdr[3] {
        0x01 => {
            let mut a = [0u8; 4];
            tcp.read_exact(&mut a).await.map_err(|e| e.to_string())?;
            Ipv4Addr::from(a).to_string()
        }
        0x03 => {
            let mut len = [0u8; 1];
            tcp.read_exact(&mut len).await.map_err(|e| e.to_string())?;
            let mut d = vec![0u8; len[0] as usize];
            tcp.read_exact(&mut d).await.map_err(|e| e.to_string())?;
            String::from_utf8(d).map_err(|_| "域名不是合法 UTF-8".to_string())?
        }
        0x04 => {
            let mut a = [0u8; 16];
            tcp.read_exact(&mut a).await.map_err(|e| e.to_string())?;
            Ipv6Addr::from(a).to_string()
        }
        _ => {
            let _ = tcp.write_all(&[0x05, 0x08, 0, 1, 0, 0, 0, 0, 0, 0]).await;
            return Err("不支持的地址类型".into());
        }
    };
    let mut pb = [0u8; 2];
    tcp.read_exact(&mut pb).await.map_err(|e| e.to_string())?;
    let port = u16::from_be_bytes(pb);

    if cmd != 0x01 {
        let _ = tcp.write_all(&[0x05, 0x07, 0, 1, 0, 0, 0, 0, 0, 0]).await;
        return Err(format!("不支持的 SOCKS 命令 {cmd}"));
    }
    match open_remote(&handle, &host, port).await {
        Ok(remote) => {
            tcp.write_all(&[0x05, 0x00, 0, 1, 0, 0, 0, 0, 0, 0])
                .await
                .map_err(|e| e.to_string())?;
            relay(tcp, remote, &[]).await
        }
        Err(e) => {
            // 0x05 连接被拒绝，尽量贴近实际语义
            let _ = tcp.write_all(&[0x05, 0x05, 0, 1, 0, 0, 0, 0, 0, 0]).await;
            Err(e)
        }
    }
}

async fn http_proxy(
    mut tcp: TcpStream,
    first: u8,
    handle: Arc<client::Handle<LtermHandler>>,
) -> Result<(), String> {
    let mut buf = vec![first];
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HTTP_HEADER {
            let _ = tcp
                .write_all(b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 0\r\n\r\n")
                .await;
            return Err("HTTP 请求头过大".into());
        }
        let n = tcp.read(&mut chunk).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let header = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let leftover = buf[header_end + 4..].to_vec();
    let mut lines = header.split("\r\n");
    let Some(req_line) = lines.next() else {
        return Err("空 HTTP 请求".into());
    };
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = parse_host_port(&target, 443)?;
        match open_remote(&handle, &host, port).await {
            Ok(remote) => {
                tcp.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .map_err(|e| e.to_string())?;
                relay(tcp, remote, &leftover).await
            }
            Err(e) => {
                let _ = tcp
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                    .await;
                Err(e)
            }
        }
    } else {
        // 普通 HTTP 代理请求：绝对 URI → 源站请求行
        let (host, port, path) = parse_absolute_uri(&target, &header)?;
        let mut out = format!("{method} {path} {version}\r\n");
        let mut has_host = false;
        for line in lines {
            if line.is_empty() {
                continue;
            }
            let lower = line.to_ascii_lowercase();
            if lower.starts_with("proxy-connection:")
                || lower.starts_with("connection:")
                || lower.starts_with("keep-alive:")
            {
                continue;
            }
            if lower.starts_with("host:") {
                has_host = true;
            }
            out.push_str(line);
            out.push_str("\r\n");
        }
        if !has_host {
            out.push_str(&format!("Host: {host}\r\n"));
        }
        // 强制短连接：同一隧道后续请求还是绝对 URI，源站无法直接处理
        out.push_str("Connection: close\r\n\r\n");
        match open_remote(&handle, &host, port).await {
            Ok(remote) => {
                let mut all = out.into_bytes();
                all.extend_from_slice(&leftover);
                relay(tcp, remote, &all).await
            }
            Err(e) => {
                let _ = tcp
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                    .await;
                Err(e)
            }
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn parse_host_port(s: &str, default_port: u16) -> Result<(String, u16), String> {
    if let Some(rest) = s.strip_prefix('[') {
        // IPv6 字面量：[::1]:443
        let (host, tail) = rest.split_once(']').ok_or("目标地址格式错误")?;
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| "目标端口不合法".to_string())?,
            None => default_port,
        };
        return Ok((host.to_string(), port));
    }
    match s.rsplit_once(':') {
        Some((host, p)) if !host.contains(':') => {
            let port = p.parse::<u16>().map_err(|_| "目标端口不合法".to_string())?;
            Ok((host.to_string(), port))
        }
        _ => Ok((s.to_string(), default_port)),
    }
}

fn parse_absolute_uri(target: &str, header: &str) -> Result<(String, u16, String), String> {
    if let Some(rest) = target
        .strip_prefix("http://")
        .or_else(|| target.strip_prefix("https://"))
    {
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let (host, port) = parse_host_port(authority, 80)?;
        return Ok((host, port, path.to_string()));
    }
    // 非绝对 URI：退回 Host 头，路径原样转发
    let host_line = header
        .split("\r\n")
        .find(|l| l.to_ascii_lowercase().starts_with("host:"))
        .map(|l| l[5..].trim().to_string())
        .ok_or("HTTP 请求缺少 Host")?;
    let (host, port) = parse_host_port(&host_line, 80)?;
    let path = if target.starts_with('/') {
        target.to_string()
    } else {
        format!("/{target}")
    };
    Ok((host, port, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_port_parsing_supports_ipv6_and_defaults() {
        assert_eq!(parse_host_port("example.com:8080", 80).unwrap(), ("example.com".into(), 8080));
        assert_eq!(parse_host_port("example.com", 80).unwrap(), ("example.com".into(), 80));
        assert_eq!(parse_host_port("[::1]:443", 80).unwrap(), ("::1".into(), 443));
        assert_eq!(parse_host_port("[::1]", 80).unwrap(), ("::1".into(), 80));
        assert!(parse_host_port("example.com:bad", 80).is_err());
    }

    #[test]
    fn absolute_uri_parsing_rewrites_to_origin_form() {
        assert_eq!(
            parse_absolute_uri("http://example.com/a?b=1", "").unwrap(),
            ("example.com".into(), 80, "/a?b=1".into())
        );
        assert_eq!(
            parse_absolute_uri("http://example.com:8080", "").unwrap(),
            ("example.com".into(), 8080, "/".into())
        );
        assert_eq!(
            parse_absolute_uri("/path", "GET /path HTTP/1.1\r\nHost: 10.0.0.2:9000\r\n").unwrap(),
            ("10.0.0.2".into(), 9000, "/path".into())
        );
    }
}
