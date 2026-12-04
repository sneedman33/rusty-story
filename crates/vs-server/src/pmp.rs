//! NAT-PMP (RFC 6886) port mapping.
//!
//! Vanilla's `ServerSystemUpnp` tries PMP first and falls back to UPnP
//! (`Mono.Nat` `PortMapper.Pmp`). This is the dependency-free equivalent used
//! by the `/upnp` manager: discover the default gateway from the kernel route
//! table, request the external address, then map UDP and TCP for the server
//! port. Lifetime-zero requests delete the mappings.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use tokio::net::UdpSocket;

const PMP_PORT: u16 = 5351;
const REQUEST_TIMEOUT: Duration = Duration::from_millis(250);
const REQUEST_TRIES: usize = 3;

#[derive(Debug, Clone, Copy)]
pub struct PmpMapping {
    pub gateway: Ipv4Addr,
    pub external_ip: Ipv4Addr,
    pub lifetime: u32,
}

pub async fn map(port: u16, lifetime: u32) -> Result<PmpMapping> {
    let gateway = default_gateway().context("no IPv4 default gateway")?;
    let socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .context("bind NAT-PMP client socket")?;
    socket
        .connect(SocketAddr::from((gateway, PMP_PORT)))
        .await
        .context("connect to the NAT-PMP gateway")?;

    let external_ip = external_address(&socket).await?;
    let mapping = PmpMapping {
        gateway,
        external_ip,
        lifetime,
    };
    if let Err(err) = request_map(&socket, 1, port, port, lifetime).await {
        bail!("NAT-PMP UDP mapping failed: {err:#}");
    }
    if let Err(err) = request_map(&socket, 2, port, port, lifetime).await {
        let _ = request_map(&socket, 1, port, port, 0).await;
        bail!("NAT-PMP TCP mapping failed: {err:#}");
    }
    Ok(mapping)
}

pub async fn renew(mapping: &PmpMapping, port: u16) -> Result<()> {
    let socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .context("bind NAT-PMP client socket")?;
    socket
        .connect(SocketAddr::from((mapping.gateway, PMP_PORT)))
        .await
        .context("connect to the NAT-PMP gateway")?;
    request_map(&socket, 1, port, port, mapping.lifetime)
        .await
        .context("renew NAT-PMP UDP mapping")?;
    request_map(&socket, 2, port, port, mapping.lifetime)
        .await
        .context("renew NAT-PMP TCP mapping")?;
    Ok(())
}

pub async fn unmap(mapping: &PmpMapping, port: u16) {
    let Ok(socket) = UdpSocket::bind("0.0.0.0:0").await else {
        return;
    };
    if socket
        .connect(SocketAddr::from((mapping.gateway, PMP_PORT)))
        .await
        .is_err()
    {
        return;
    }
    let _ = request_map(&socket, 1, port, port, 0).await;
    let _ = request_map(&socket, 2, port, port, 0).await;
}

async fn request(socket: &UdpSocket, payload: &[u8]) -> Result<Vec<u8>> {
    let mut buffer = [0u8; 32];
    for _ in 0..REQUEST_TRIES {
        socket
            .send(payload)
            .await
            .context("send NAT-PMP request")?;
        match tokio::time::timeout(REQUEST_TIMEOUT, socket.recv(&mut buffer)).await {
            Ok(Ok(len)) => return Ok(buffer[..len].to_vec()),
            Ok(Err(err)) => return Err(err).context("receive NAT-PMP response"),
            Err(_) => continue,
        }
    }
    Err(anyhow!("NAT-PMP gateway did not answer after {REQUEST_TRIES} tries"))
}

async fn external_address(socket: &UdpSocket) -> Result<Ipv4Addr> {
    let response = request(socket, &[0, 0]).await?;
    if response.len() < 12 {
        bail!("short NAT-PMP external-address response ({})", response.len());
    }
    check_response(&response, 128)?;
    Ok(Ipv4Addr::new(
        response[8],
        response[9],
        response[10],
        response[11],
    ))
}

async fn request_map(
    socket: &UdpSocket,
    opcode: u8,
    internal_port: u16,
    external_port: u16,
    lifetime: u32,
) -> Result<()> {
    let mut payload = Vec::with_capacity(12);
    payload.push(0);
    payload.push(opcode);
    payload.extend_from_slice(&[0, 0]);
    payload.extend_from_slice(&internal_port.to_be_bytes());
    payload.extend_from_slice(&external_port.to_be_bytes());
    payload.extend_from_slice(&lifetime.to_be_bytes());
    let response = request(socket, &payload).await?;
    if response.len() < 8 {
        bail!("short NAT-PMP map response ({})", response.len());
    }
    check_response(&response, 128 + opcode)?;
    Ok(())
}

fn check_response(response: &[u8], expected_opcode: u8) -> Result<()> {
    if response[0] != 0 {
        bail!("unsupported NAT-PMP version {}", response[0]);
    }
    if response[1] != expected_opcode {
        bail!(
            "unexpected NAT-PMP opcode {} (want {expected_opcode})",
            response[1]
        );
    }
    let result = u16::from_be_bytes([response[2], response[3]]);
    if result != 0 {
        bail!("NAT-PMP result code {result}");
    }
    Ok(())
}

/// Parse the IPv4 default gateway from Linux's `/proc/net/route`.
fn default_gateway() -> Option<Ipv4Addr> {
    let text = std::fs::read_to_string("/proc/net/route").ok()?;
    for line in text.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let _interface = fields.next()?;
        let destination = fields.next()?;
        let gateway = fields.next()?;
        if destination != "00000000" {
            continue;
        }
        let raw = u32::from_str_radix(gateway, 16).ok()?;
        if raw == 0 {
            continue;
        }
        return Some(Ipv4Addr::from(raw.to_le_bytes()));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_hex_is_little_endian() {
        let raw = u32::from_str_radix("0102A8C0", 16).unwrap();
        assert_eq!(Ipv4Addr::from(raw.to_le_bytes()), Ipv4Addr::new(192, 168, 2, 1));
    }

    #[test]
    fn map_request_layout_matches_rfc6886() {
        let mut request = Vec::new();
        request.push(0);
        request.push(2);
        request.extend_from_slice(&[0, 0]);
        request.extend_from_slice(&25565u16.to_be_bytes());
        request.extend_from_slice(&25565u16.to_be_bytes());
        request.extend_from_slice(&3600u32.to_be_bytes());
        assert_eq!(
            request,
            vec![0, 2, 0, 0, 0x63, 0xDD, 0x63, 0xDD, 0, 0, 0x0E, 0x10]
        );
    }

    #[test]
    fn response_validation_rejects_errors() {
        // version 0, opcode 129 (UDP map), result 2, epoch, ports, lifetime
        let response = [0, 129, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(check_response(&response, 129).is_err());
        let ok = [0, 129, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert!(check_response(&ok, 129).is_ok());
    }
}
