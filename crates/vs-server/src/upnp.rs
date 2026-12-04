//! UPnP IGD port mapping (TCP + UDP).
//!
//! Vanilla uses Open.Nat/Mono.Nat (`ServerSystemUpnp`). This is a small,
//! dependency-free IGD implementation: SSDP discovery, device-description
//! parsing, SOAP `AddPortMapping`/`DeletePortMapping`/`GetExternalIPAddress`,
//! a 600 s lease with nine-minute renewal, and `/upnp on|off` runtime control.

use std::collections::HashSet;
use std::fmt;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use quick_xml::events::Event;
use quick_xml::Reader;
use tokio::net::UdpSocket;
use tracing::{debug, info, warn};

use crate::packets;
use crate::pmp;
use crate::session::ServerState;

const SSDP_ADDRESS: &str = "239.255.255.250:1900";
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
const LEASE_SECONDS: u32 = 600;
const RENEW_SECONDS: u64 = 540;
/// NAT-PMP has no permanent mapping; use one hour and renew halfway.
const PMP_LIFETIME: u32 = 3600;

#[derive(Debug, Clone)]
struct IgdService {
    service_type: String,
    control_url: String,
}

#[derive(Debug, Clone)]
struct ActiveMapping {
    service_type: String,
    control_url: String,
    internal_client: String,
}

#[derive(Debug)]
enum UpnpError {
    Message(String),
    Fault(i32),
}

impl fmt::Display for UpnpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(message) => f.write_str(message),
            Self::Fault(code) => write!(f, "UPnP SOAP fault {code}"),
        }
    }
}

impl std::error::Error for UpnpError {}

pub struct UpnpManager {
    port: u16,
    infinite_lifetime: bool,
    enabled: AtomicBool,
    generation: AtomicU64,
    mapping: Mutex<Option<ActiveMapping>>,
    pmp: Mutex<Option<pmp::PmpMapping>>,
    external_ip: RwLock<Option<String>>,
    state: OnceLock<Weak<ServerState>>,
    client: reqwest::Client,
}

impl UpnpManager {
    pub fn new(port: u16, infinite_lifetime: bool) -> Self {
        Self {
            port,
            infinite_lifetime,
            enabled: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            mapping: Mutex::new(None),
            pmp: Mutex::new(None),
            external_ip: RwLock::new(None),
            state: OnceLock::new(),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(4))
                .no_proxy()
                .build()
                .unwrap_or_default(),
        }
    }

    /// Install the weak server back-reference used for ServerInfo chat
    /// notifications. This must happen after `Arc<ServerState>` exists.
    pub fn attach_state(&self, state: &Arc<ServerState>) {
        let _ = self.state.set(Arc::downgrade(state));
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn status(&self) -> String {
        if !self.is_enabled() {
            return "UPnP is off".to_string();
        }
        if self.mapping.lock().expect("upnp mapping lock").is_none() {
            return format!(
                "UPnP is on; searching for an IGD for TCP/UDP port {}...",
                self.port
            );
        }
        match self
            .external_ip
            .read()
            .expect("upnp external ip lock")
            .clone()
        {
            Some(ip) => format!(
                "UPnP port mapping active for TCP/UDP {} (external IP {ip})",
                self.port
            ),
            None => format!(
                "UPnP port mapping active for TCP/UDP {} (external IP unknown)",
                self.port
            ),
        }
    }

    pub fn start(self: &Arc<Self>) {
        if self.enabled.swap(true, Ordering::AcqRel) {
            return;
        }
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.broadcast_info("Begin searching for PMP and UPnP devices...");
        info!("UPnP: begin searching for PMP and UPnP devices");
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            manager.discover_and_map(generation).await;
        });
    }

    pub fn stop(&self) {
        let was_enabled = self.enabled.swap(false, Ordering::AcqRel);
        self.generation.fetch_add(1, Ordering::AcqRel);
        let pmp_mapping = self.pmp.lock().expect("pmp mapping lock").take();
        if let Some(mapping) = pmp_mapping {
            let port = self.port;
            self.external_ip
                .write()
                .expect("upnp external ip lock")
                .take();
            info!("PMP: deleting port mapping");
            tokio::spawn(async move {
                pmp::unmap(&mapping, port).await;
            });
            return;
        }
        let Some(mapping) = self.mapping.lock().expect("upnp mapping lock").take() else {
            if was_enabled {
                info!("UPnP: disabled (no active port mapping)");
            }
            return;
        };
        let ip = self
            .external_ip
            .write()
            .expect("upnp external ip lock")
            .take();
        if let Some(ip) = &ip {
            info!("UPnP: deleting port mapping on device with external ip {ip}");
        } else {
            info!("UPnP: deleting port mapping");
        }
        let manager = self.clone_for_delete();
        tokio::spawn(async move {
            let _ = manager.delete_port(&mapping, "TCP").await;
            let _ = manager.delete_port(&mapping, "UDP").await;
        });
    }

    /// Delete the mappings inline for graceful shutdown.
    pub async fn shutdown(&self) {
        self.enabled.store(false, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        let pmp_mapping = self.pmp.lock().expect("pmp mapping lock").take();
        if let Some(mapping) = pmp_mapping {
            self.external_ip
                .write()
                .expect("upnp external ip lock")
                .take();
            info!("PMP: deleting port mapping");
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                pmp::unmap(&mapping, self.port),
            )
            .await;
            return;
        }
        let Some(mapping) = self.mapping.lock().expect("upnp mapping lock").take() else {
            return;
        };
        let ip = self
            .external_ip
            .write()
            .expect("upnp external ip lock")
            .take();
        match ip {
            Some(ip) => info!("UPnP: deleting port mapping on device with external ip {ip}"),
            None => info!("UPnP: deleting port mapping"),
        }
        let _ = tokio::time::timeout(Duration::from_secs(4), async {
            let _ = self.delete_port(&mapping, "TCP").await;
            let _ = self.delete_port(&mapping, "UDP").await;
        })
        .await;
    }

    fn clone_for_delete(&self) -> DeleteHandle {
        DeleteHandle {
            client: self.client.clone(),
            port: self.port,
        }
    }

    fn broadcast_info(&self, message: &str) {
        let Some(state) = self.state.get().and_then(Weak::upgrade) else {
            return;
        };
        state
            .world
            .broadcast(&packets::chat_line(message, -1, 7), None);
    }

    async fn discover_and_map(self: &Arc<Self>, generation: u64) {
        // Vanilla `ServerSystemUpnp` tries PMP before UPnP (`Mono.Nat`
        // `PortMapper.Pmp`). PMP is simpler and works on routers that expose
        // no IGD, so use it when the gateway answers.
        match pmp::map(self.port, PMP_LIFETIME).await {
            Ok(mapping) => {
                if generation != self.generation.load(Ordering::Acquire) || !self.is_enabled() {
                    pmp::unmap(&mapping, self.port).await;
                    return;
                }
                *self.pmp.lock().expect("pmp mapping lock") = Some(mapping);
                *self.external_ip.write().expect("upnp external ip lock") =
                    Some(mapping.external_ip.to_string());
                let message = format!(
                    "PMP device found. Created mapping for TCP/UDP port {}!",
                    self.port
                );
                info!("PMP: {message}");
                self.broadcast_info(&message);
                self.spawn_pmp_renewal(generation);
                return;
            }
            Err(err) => debug!("PMP: no port mapping: {err:#}"),
        }
        let result = self.discover_and_map_inner(generation).await;
        if generation != self.generation.load(Ordering::Acquire) || !self.is_enabled() {
            return;
        }
        match result {
            Ok((mapping, external_ip)) => {
                if generation != self.generation.load(Ordering::Acquire) || !self.is_enabled() {
                    let handle = self.clone_for_delete();
                    let _ = handle.delete_port(&mapping, "TCP").await;
                    let _ = handle.delete_port(&mapping, "UDP").await;
                    return;
                }
                *self.mapping.lock().expect("upnp mapping lock") = Some(mapping);
                *self.external_ip.write().expect("upnp external ip lock") = external_ip.clone();
                let message = match &external_ip {
                    Some(ip) if !is_private_ip(ip) => format!(
                        "Device with external ip {ip} found. Created mapping for TCP/UDP port {}!",
                        self.port
                    ),
                    Some(ip) => format!(
                        "Device with external ip {ip} found, but this is a private ip! Created mapping for TCP/UDP port {} anyway.",
                        self.port
                    ),
                    None => format!(
                        "UPnP device found. Created mapping for TCP/UDP port {}!",
                        self.port
                    ),
                };
                info!("UPnP: {message}");
                self.broadcast_info(&message);
                if !self.infinite_lifetime {
                    self.spawn_renewal(generation);
                }
            }
            Err(err) => {
                warn!("UPnP: no port mapping created: {err:#}");
                self.broadcast_info(&format!(
                    "No UPnP device found for TCP/UDP port {}; forward the port manually.",
                    self.port
                ));
                self.enabled.store(false, Ordering::Release);
            }
        }
    }

    async fn discover_and_map_inner(
        &self,
        generation: u64,
    ) -> Result<(ActiveMapping, Option<String>)> {
        let service = discover().await?;
        if generation != self.generation.load(Ordering::Acquire) || !self.is_enabled() {
            return Err(anyhow!("UPnP start cancelled"));
        }
        let local_ip = local_ip().await.context("determine local LAN address")?;
        let internal_client = local_ip.to_string();
        let mapping = ActiveMapping {
            service_type: service.service_type.clone(),
            control_url: service.control_url.clone(),
            internal_client,
        };
        self.add_port(&mapping, "TCP").await?;
        if let Err(err) = self.add_port(&mapping, "UDP").await {
            let _ = self.delete_port(&mapping, "TCP").await;
            return Err(err.into());
        }
        let external_ip = self.get_external_ip(&mapping).await.ok();
        Ok((mapping, external_ip))
    }

    fn spawn_pmp_renewal(self: &Arc<Self>, generation: u64) {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                let Some(mapping) = *manager.pmp.lock().expect("pmp mapping lock") else {
                    break;
                };
                let sleep_secs = u64::from(mapping.lifetime / 2).max(30);
                tokio::time::sleep(Duration::from_secs(sleep_secs)).await;
                if generation != manager.generation.load(Ordering::Acquire)
                    || !manager.is_enabled()
                {
                    break;
                }
                if let Err(err) = pmp::renew(&mapping, manager.port).await {
                    warn!("PMP: failed to renew port mapping: {err:#}");
                    manager.stop();
                    break;
                }
            }
        });
    }

    fn spawn_renewal(self: &Arc<Self>, generation: u64) {
        let manager = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(RENEW_SECONDS)).await;
                if generation != manager.generation.load(Ordering::Acquire) || !manager.is_enabled()
                {
                    break;
                }
                let Some(mapping) = manager.mapping.lock().expect("upnp mapping lock").clone()
                else {
                    break;
                };
                let result = async {
                    manager.add_port(&mapping, "TCP").await?;
                    manager.add_port(&mapping, "UDP").await?;
                    Ok::<_, UpnpError>(())
                }
                .await;
                if let Err(err) = result {
                    warn!("UPnP: failed to renew port mapping: {err}");
                    manager.stop();
                    break;
                }
                if let Ok(ip) = manager.get_external_ip(&mapping).await {
                    *manager.external_ip.write().expect("upnp external ip lock") = Some(ip);
                }
            }
        });
    }

    async fn add_port(&self, mapping: &ActiveMapping, protocol: &str) -> Result<(), UpnpError> {
        let lease = if self.infinite_lifetime {
            0
        } else {
            LEASE_SECONDS
        };
        match self.add_port_with_lease(mapping, protocol, lease).await {
            Ok(()) => Ok(()),
            Err(UpnpError::Fault(725)) if lease != 0 => {
                // Some routers only support permanent leases.
                self.add_port_with_lease(mapping, protocol, 0).await
            }
            Err(UpnpError::Fault(718)) => {
                // ConflictInMappingEntry: replace the stale mapping.
                let _ = self.delete_port(mapping, protocol).await;
                self.add_port_with_lease(mapping, protocol, lease).await
            }
            Err(err) => Err(err),
        }
    }

    async fn add_port_with_lease(
        &self,
        mapping: &ActiveMapping,
        protocol: &str,
        lease: u32,
    ) -> Result<(), UpnpError> {
        let description = format!("Vintage Story {protocol}");
        let args = format!(
            "<NewRemoteHost></NewRemoteHost>\
             <NewExternalPort>{}</NewExternalPort>\
             <NewProtocol>{protocol}</NewProtocol>\
             <NewInternalPort>{}</NewInternalPort>\
             <NewInternalClient>{}</NewInternalClient>\
             <NewEnabled>1</NewEnabled>\
             <NewPortMappingDescription>{description}</NewPortMappingDescription>\
             <NewLeaseDuration>{lease}</NewLeaseDuration>",
            self.port, self.port, mapping.internal_client
        );
        self.soap(mapping, "AddPortMapping", &args)
            .await
            .map(|_| ())
    }

    async fn delete_port(&self, mapping: &ActiveMapping, protocol: &str) -> Result<(), UpnpError> {
        let args = format!(
            "<NewRemoteHost></NewRemoteHost>\
             <NewExternalPort>{}</NewExternalPort>\
             <NewProtocol>{protocol}</NewProtocol>",
            self.port
        );
        self.soap(mapping, "DeletePortMapping", &args)
            .await
            .map(|_| ())
    }

    async fn get_external_ip(&self, mapping: &ActiveMapping) -> Result<String, UpnpError> {
        let body = self.soap(mapping, "GetExternalIPAddress", "").await?;
        tag_text(&body, "NewExternalIPAddress")
            .filter(|ip| !ip.is_empty())
            .ok_or_else(|| UpnpError::Message("missing NewExternalIPAddress".to_string()))
    }

    async fn soap(
        &self,
        mapping: &ActiveMapping,
        action: &str,
        args: &str,
    ) -> Result<String, UpnpError> {
        let envelope = format!(
            "<?xml version=\"1.0\"?>\
             <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
             s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
             <s:Body><u:{action} xmlns:u=\"{}\">{args}</u:{action}></s:Body></s:Envelope>",
            mapping.service_type
        );
        let response = self
            .client
            .post(&mapping.control_url)
            .header(
                "SOAPAction",
                format!("\"{}#{action}\"", mapping.service_type),
            )
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .body(envelope)
            .send()
            .await
            .map_err(|err| UpnpError::Message(err.to_string()))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|err| UpnpError::Message(err.to_string()))?;
        if let Some(code) = fault_code(&text) {
            return Err(UpnpError::Fault(code));
        }
        if !status.is_success() {
            return Err(UpnpError::Message(format!("HTTP {status}: {text}")));
        }
        Ok(text)
    }
}

/// Small helper used after shutdown/disable without keeping the manager alive.
struct DeleteHandle {
    client: reqwest::Client,
    port: u16,
}

impl DeleteHandle {
    async fn delete_port(&self, mapping: &ActiveMapping, protocol: &str) -> Result<(), UpnpError> {
        let args = format!(
            "<NewRemoteHost></NewRemoteHost>\
             <NewExternalPort>{}</NewExternalPort>\
             <NewProtocol>{protocol}</NewProtocol>",
            self.port
        );
        let envelope = format!(
            "<?xml version=\"1.0\"?>\
             <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
             s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
             <s:Body><u:DeletePortMapping xmlns:u=\"{}\">{args}</u:DeletePortMapping></s:Body></s:Envelope>",
            mapping.service_type
        );
        let response = self
            .client
            .post(&mapping.control_url)
            .header(
                "SOAPAction",
                format!("\"{}#DeletePortMapping\"", mapping.service_type),
            )
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .body(envelope)
            .send()
            .await
            .map_err(|err| UpnpError::Message(err.to_string()))?;
        if !response.status().is_success() {
            return Err(UpnpError::Message(format!("HTTP {}", response.status())));
        }
        Ok(())
    }
}

async fn discover() -> Result<IgdService> {
    let socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .context("bind SSDP socket")?;
    let _ = socket.set_multicast_ttl_v4(2);
    let search = "M-SEARCH * HTTP/1.1\r\n\
                  HOST: 239.255.255.250:1900\r\n\
                  MAN: \"ssdp:discover\"\r\n\
                  MX: 2\r\n\
                  ST: {}\r\n\r\n";
    for service in [
        "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
        "urn:schemas-upnp-org:service:WANIPConnection:1",
        "urn:schemas-upnp-org:service:WANPPPConnection:1",
    ] {
        let message = search.replace("{}", service);
        let _ = socket.send_to(message.as_bytes(), SSDP_ADDRESS).await;
    }

    let deadline = tokio::time::Instant::now() + DISCOVERY_TIMEOUT;
    let mut locations = HashSet::new();
    loop {
        let mut buffer = [0u8; 4096];
        let received = tokio::time::timeout_at(deadline, socket.recv_from(&mut buffer)).await;
        let Ok(Ok((len, peer))) = received else {
            break;
        };
        let text = String::from_utf8_lossy(&buffer[..len]);
        if let Some(location) = ssdp_location(&text) {
            if locations.insert(location.clone()) {
                if let Ok(service) = service_from_location(&location).await {
                    return Ok(service);
                }
            }
        } else {
            tracing::debug!("UPnP: SSDP response from {peer} without LOCATION");
        }
    }
    Err(anyhow!(
        "no UPnP Internet Gateway Device answered SSDP within {} seconds",
        DISCOVERY_TIMEOUT.as_secs()
    ))
}

async fn service_from_location(location: &str) -> Result<IgdService> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .no_proxy()
        .build()?;
    let response = client.get(location).send().await?;
    if !response.status().is_success() {
        return Err(anyhow!("device description HTTP {}", response.status()));
    }
    let xml = response.text().await?;
    let (url_base, service) = parse_description(&xml)
        .ok_or_else(|| anyhow!("no WANIPConnection/WANPPPConnection service"))?;
    let base = url_base.as_deref().unwrap_or(location).to_string();
    let base = reqwest::Url::parse(&base)
        .or_else(|_| reqwest::Url::parse(location))
        .context("parse UPnP device URL")?;
    let control_url = base
        .join(&service.control_url)
        .context("resolve UPnP control URL")?
        .to_string();
    Ok(IgdService {
        service_type: service.service_type,
        control_url,
    })
}

fn parse_description(xml: &str) -> Option<(Option<String>, IgdService)> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut current = String::new();
    let mut in_service = false;
    let mut service_type: Option<String> = None;
    let mut control_url: Option<String> = None;
    let mut url_base: Option<String> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(event)) | Ok(Event::Empty(event)) => {
                current = String::from_utf8_lossy(event.local_name().as_ref()).to_string();
                if current == "service" {
                    in_service = true;
                    service_type = None;
                    control_url = None;
                }
            }
            Ok(Event::Text(event)) => {
                let text = event.decode().unwrap_or_default().trim().to_string();
                if text.is_empty() {
                    continue;
                }
                if in_service && current == "serviceType" {
                    service_type = Some(text);
                } else if in_service && current == "controlURL" {
                    control_url = Some(text);
                } else if !in_service && current == "URLBase" {
                    url_base = Some(text);
                }
            }
            Ok(Event::End(event)) => {
                let name = String::from_utf8_lossy(event.local_name().as_ref()).to_string();
                if name == "service" {
                    if let (Some(service_type), Some(control_url)) =
                        (service_type.take(), control_url.take())
                    {
                        if !control_url.is_empty() && is_wan_service(&service_type) {
                            return Some((
                                url_base,
                                IgdService {
                                    service_type,
                                    control_url,
                                },
                            ));
                        }
                    }
                    in_service = false;
                }
                current.clear();
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    None
}

fn is_wan_service(service_type: &str) -> bool {
    service_type.contains("WANIPConnection") || service_type.contains("WANPPPConnection")
}

fn ssdp_location(response: &str) -> Option<String> {
    for line in response.lines() {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("location") {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    None
}

fn tag_text(xml: &str, tag: &str) -> Option<String> {
    let mut search = 0;
    while let Some(offset) = xml[search..].find('<') {
        let open = search + offset;
        let after = &xml[open + 1..];
        let end = after.find('>')?;
        let raw = after[..end].trim();
        if raw.ends_with('/') {
            search = open + 1;
            continue;
        }
        let raw_name = raw.split_whitespace().next().unwrap_or(raw);
        let local = raw_name.rsplit(':').next().unwrap_or(raw_name);
        if local == tag {
            let start = open + 1 + end + 1;
            for close in [format!("</{raw}>"), format!("</{tag}>")] {
                if let Some(rel) = xml[start..].find(&close) {
                    return Some(xml[start..start + rel].trim().to_string());
                }
            }
        }
        search = open + 1;
    }
    None
}

fn fault_code(xml: &str) -> Option<i32> {
    tag_text(xml, "errorCode")
        .or_else(|| tag_text(xml, "ErrorCode"))
        .and_then(|value| value.parse().ok())
}

fn is_private_ip(ip: &str) -> bool {
    let Ok(ip) = ip.parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback(),
    }
}

async fn local_ip() -> Result<IpAddr> {
    for destination in ["8.8.8.8:80", "1.1.1.1:80"] {
        let socket = UdpSocket::bind("0.0.0.0:0")
            .await
            .context("bind local-IP probe socket")?;
        if socket.connect(destination).await.is_ok() {
            if let Ok(address) = socket.local_addr() {
                let ip = address.ip();
                if !ip.is_unspecified() && !ip.is_loopback() {
                    return Ok(ip);
                }
            }
        }
    }
    Err(anyhow!(
        "could not determine a non-loopback LAN address for the UPnP mapping"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wireless_router_description() {
        let xml = r#"<?xml version="1.0"?>
        <root xmlns="urn:schemas-upnp-org:device-1-0">
          <URLBase>http://192.168.1.1:5000/</URLBase>
          <device>
            <deviceList><device><serviceList>
              <service>
                <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
                <controlURL>/ctl/IPConn</controlURL>
              </service>
            </serviceList></device></deviceList>
          </device>
        </root>"#;
        let (base, service) = parse_description(xml).expect("service");
        assert_eq!(base.as_deref(), Some("http://192.168.1.1:5000/"));
        assert_eq!(
            service.service_type,
            "urn:schemas-upnp-org:service:WANIPConnection:1"
        );
        assert_eq!(service.control_url, "/ctl/IPConn");
        let url = reqwest::Url::parse(base.as_deref().unwrap())
            .unwrap()
            .join(&service.control_url)
            .unwrap();
        assert_eq!(url.as_str(), "http://192.168.1.1:5000/ctl/IPConn");
    }

    #[test]
    fn parses_ssdp_location_and_soap_faults() {
        let response = "HTTP/1.1 200 OK\r\n\
                        CACHE-CONTROL: max-age=120\r\n\
                        LOCATION: http://192.168.1.1:1900/rootDesc.xml\r\n\
                        ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n";
        assert_eq!(
            ssdp_location(response).as_deref(),
            Some("http://192.168.1.1:1900/rootDesc.xml")
        );
        let fault = "<s:Envelope><s:Body><s:Fault><detail><UPnPError><errorCode>725</errorCode></UPnPError></detail></s:Fault></s:Body></s:Envelope>";
        assert_eq!(fault_code(fault), Some(725));
        assert_eq!(
            tag_text("<e:errorCode>718</e:errorCode>", "errorCode").as_deref(),
            Some("718")
        );
    }

    #[test]
    fn private_ip_detection_matches_vanilla_message() {
        assert!(is_private_ip("192.168.1.2"));
        assert!(is_private_ip("10.0.0.1"));
        assert!(is_private_ip("127.0.0.1"));
        assert!(!is_private_ip("203.0.113.5"));
    }
}
