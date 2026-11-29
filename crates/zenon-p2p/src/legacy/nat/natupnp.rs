//! UPnP IGDv1 / IGDv2 discovery and SOAP port mapping (`p2p/legacy/nat/natupnp.go`).

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

use super::Nat;
use crate::peer_error::P2pError;

pub const SOAP_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

pub const URN_WAN_CONNECTION_DEVICE_1: &str = "urn:schemas-upnp-org:device:WANConnectionDevice:1";
pub const URN_WAN_CONNECTION_DEVICE_2: &str = "urn:schemas-upnp-org:device:WANConnectionDevice:2";
pub const URN_WAN_IP_CONNECTION_1: &str = "urn:schemas-upnp-org:service:WANIPConnection:1";
pub const URN_WAN_IP_CONNECTION_2: &str = "urn:schemas-upnp-org:service:WANIPConnection:2";
pub const URN_WAN_PPP_CONNECTION_1: &str = "urn:schemas-upnp-org:service:WANPPPConnection:1";

const SSDP_MULTICAST: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);

/// Abstract SOAP client matching Go's `upnpClient`.
pub trait UpnpClient: Send + Sync {
    fn get_external_ip_address(&self) -> BoxFuture<'_, Result<String, P2pError>>;
    #[allow(clippy::too_many_arguments)]
    fn add_port_mapping(
        &self,
        remote_host: &str,
        external_port: u16,
        protocol: &str,
        internal_port: u16,
        internal_client: &str,
        enabled: bool,
        description: &str,
        lease_duration: u32,
    ) -> BoxFuture<'_, Result<(), P2pError>>;
    fn delete_port_mapping(
        &self,
        remote_host: &str,
        external_port: u16,
        protocol: &str,
    ) -> BoxFuture<'_, Result<(), P2pError>>;
    fn get_nat_rsip_status(&self) -> BoxFuture<'_, Result<(bool, bool), P2pError>>;
}

/// Discovered UPnP service descriptor.
#[derive(Clone, Debug)]
pub struct UpnpService {
    pub service_type: String,
    pub control_url: String,
}

/// Discovered UPnP root device descriptor.
#[derive(Clone, Debug)]
pub struct RootDevice {
    pub host_port: String,
    pub base_url: String,
    pub services: Vec<UpnpService>,
}

/// Result entry returned by device search (mirroring `goupnp.MaybeRootDevice`).
#[derive(Clone, Debug)]
pub struct MaybeRootDevice {
    pub root: Option<RootDevice>,
}

/// Active UPnP IGD port mapper (`nat.upnp`).
pub struct Upnp {
    dev: RootDevice,
    service: String,
    client: Arc<dyn UpnpClient>,
}

impl Upnp {
    pub fn new(dev: RootDevice, service: impl Into<String>, client: Arc<dyn UpnpClient>) -> Self {
        Self {
            dev,
            service: service.into(),
            client,
        }
    }

    fn internal_address(&self) -> Result<IpAddr, P2pError> {
        let sock = std::net::UdpSocket::bind("0.0.0.0:0")?;
        sock.connect(&self.dev.host_port).map_err(|err| {
            P2pError::other(format!(
                "could not find local address in same net as {}: {err}",
                self.dev.host_port
            ))
        })?;
        Ok(sock.local_addr()?.ip())
    }
}

impl fmt::Display for Upnp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UPNP {}", self.service)
    }
}

impl Nat for Upnp {
    fn add_mapping(
        &self,
        protocol: &str,
        extport: u16,
        intport: u16,
        name: &str,
        lifetime: Duration,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        let protocol = protocol.to_ascii_uppercase();
        let desc = name.to_owned();
        Box::pin(async move {
            let Ok(ip) = self.internal_address() else {
                // Matches Go natupnp.go:59-62: silently succeed if no matching local iface found.
                return Ok(());
            };
            let lifetime_s = u32::try_from(lifetime.as_secs()).unwrap_or(u32::MAX);
            self.client
                .add_port_mapping(
                    "",
                    extport,
                    &protocol,
                    intport,
                    &ip.to_string(),
                    true,
                    &desc,
                    lifetime_s,
                )
                .await
        })
    }

    fn delete_mapping(
        &self,
        protocol: &str,
        extport: u16,
        _intport: u16,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        let protocol = protocol.to_ascii_uppercase();
        Box::pin(async move {
            self.client
                .delete_port_mapping("", extport, &protocol)
                .await
        })
    }

    fn external_ip(&self) -> BoxFuture<'_, Result<IpAddr, P2pError>> {
        Box::pin(async move {
            let ip_str = self.client.get_external_ip_address().await?;
            ip_str
                .trim()
                .parse::<IpAddr>()
                .map_err(|_| P2pError::other("bad IP in response"))
        })
    }
}

/// Pure-Rust HTTP/1.1 SOAP client for UPnP WANIPConnection / WANPPPConnection.
pub struct HttpSoapClient {
    host_port: String,
    control_path: String,
    service_type: String,
    timeout: Duration,
}

impl HttpSoapClient {
    pub fn new(
        host_port: impl Into<String>,
        control_path: impl Into<String>,
        service_type: impl Into<String>,
    ) -> Self {
        Self {
            host_port: host_port.into(),
            control_path: control_path.into(),
            service_type: service_type.into(),
            timeout: SOAP_REQUEST_TIMEOUT,
        }
    }

    async fn soap_call(&self, action: &str, body_inner: &str) -> Result<String, P2pError> {
        let envelope = format!(
            "<?xml version=\"1.0\"?>\
             <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
             s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
             <s:Body><u:{action} xmlns:u=\"{}\">{body_inner}</u:{action}></s:Body>\
             </s:Envelope>",
            self.service_type
        );
        let req = format!(
            "POST {} HTTP/1.1\r\n\
             Host: {}\r\n\
             Content-Type: text/xml; charset=\"utf-8\"\r\n\
             SOAPAction: \"{}#{action}\"\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n\
             {envelope}",
            self.control_path,
            self.host_port,
            self.service_type,
            envelope.len()
        );

        let raw = tokio::time::timeout(self.timeout, async {
            let mut stream = TcpStream::connect(&self.host_port).await?;
            stream.write_all(req.as_bytes()).await?;
            stream.shutdown().await?;
            let mut resp = Vec::new();
            stream.take(256 * 1024).read_to_end(&mut resp).await?;
            Ok::<Vec<u8>, std::io::Error>(resp)
        })
        .await
        .map_err(|_| P2pError::other("UPnP SOAP request timed out"))??;

        let text = String::from_utf8_lossy(&raw).into_owned();
        let (headers, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let status_line = headers.lines().next().unwrap_or("");
        if !status_line.contains(" 200 ") {
            return Err(P2pError::other(format!(
                "UPnP SOAP {action} failed: {status_line}"
            )));
        }
        Ok(body.to_owned())
    }
}

impl UpnpClient for HttpSoapClient {
    fn get_external_ip_address(&self) -> BoxFuture<'_, Result<String, P2pError>> {
        Box::pin(async move {
            let body = self.soap_call("GetExternalIPAddress", "").await?;
            extract_xml_tag(&body, "NewExternalIPAddress")
                .ok_or_else(|| P2pError::other("missing NewExternalIPAddress in SOAP response"))
        })
    }

    fn add_port_mapping(
        &self,
        remote_host: &str,
        external_port: u16,
        protocol: &str,
        internal_port: u16,
        internal_client: &str,
        enabled: bool,
        description: &str,
        lease_duration: u32,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        let inner = format!(
            "<NewRemoteHost>{remote_host}</NewRemoteHost>\
             <NewExternalPort>{external_port}</NewExternalPort>\
             <NewProtocol>{protocol}</NewProtocol>\
             <NewInternalPort>{internal_port}</NewInternalPort>\
             <NewInternalClient>{internal_client}</NewInternalClient>\
             <NewEnabled>{}</NewEnabled>\
             <NewPortMappingDescription>{}</NewPortMappingDescription>\
             <NewLeaseDuration>{lease_duration}</NewLeaseDuration>",
            u8::from(enabled),
            xml_escape(description),
        );
        Box::pin(async move {
            let _ = self.soap_call("AddPortMapping", &inner).await?;
            Ok(())
        })
    }

    fn delete_port_mapping(
        &self,
        remote_host: &str,
        external_port: u16,
        protocol: &str,
    ) -> BoxFuture<'_, Result<(), P2pError>> {
        let inner = format!(
            "<NewRemoteHost>{remote_host}</NewRemoteHost>\
             <NewExternalPort>{external_port}</NewExternalPort>\
             <NewProtocol>{protocol}</NewProtocol>"
        );
        Box::pin(async move {
            let _ = self.soap_call("DeletePortMapping", &inner).await?;
            Ok(())
        })
    }

    fn get_nat_rsip_status(&self) -> BoxFuture<'_, Result<(bool, bool), P2pError>> {
        Box::pin(async move {
            let body = self.soap_call("GetNATRSIPStatus", "").await?;
            let rsip = extract_xml_tag(&body, "NewRSIPAvailable")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            let nat = extract_xml_tag(&body, "NewNATEnabled")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            Ok((rsip, nat))
        })
    }
}

/// Searches for UPnP IGDv1 and IGDv2 gateways concurrently (`nat.discoverUPnP`).
pub(crate) async fn discover_upnp() -> Option<Arc<dyn Nat>> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<Upnp>>(2);

    let tx1 = tx.clone();
    tokio::spawn(async move {
        discover_with(
            tx1,
            URN_WAN_CONNECTION_DEVICE_1,
            |dev, svc| {
                let label = match svc.service_type.as_str() {
                    URN_WAN_IP_CONNECTION_1 => "IGDv1-IP1",
                    URN_WAN_PPP_CONNECTION_1 => "IGDv1-PPP1",
                    _ => return None,
                };
                let (host_port, control_path) = resolve_control_url(dev, &svc.control_url)?;
                let client = Arc::new(HttpSoapClient::new(
                    host_port,
                    control_path,
                    svc.service_type.clone(),
                ));
                Some(Upnp::new(dev.clone(), label, client))
            },
            ssdp_discover_devices,
        )
        .await;
    });

    tokio::spawn(async move {
        discover_with(
            tx,
            URN_WAN_CONNECTION_DEVICE_2,
            |dev, svc| {
                let label = match svc.service_type.as_str() {
                    URN_WAN_IP_CONNECTION_1 => "IGDv2-IP1",
                    URN_WAN_IP_CONNECTION_2 => "IGDv2-IP2",
                    URN_WAN_PPP_CONNECTION_1 => "IGDv2-PPP1",
                    _ => return None,
                };
                let (host_port, control_path) = resolve_control_url(dev, &svc.control_url)?;
                let client = Arc::new(HttpSoapClient::new(
                    host_port,
                    control_path,
                    svc.service_type.clone(),
                ));
                Some(Upnp::new(dev.clone(), label, client))
            },
            ssdp_discover_devices,
        )
        .await;
    });

    for _ in 0..2 {
        if let Some(Some(found)) = rx.recv().await {
            return Some(Arc::new(found));
        }
    }
    None
}

/// Injectable UPnP discovery worker (`nat.discoverWith`).
///
/// Guarantees sending **exactly one** result (`Some` or `None`) on `out`, including
/// when `discover_devices` returns an error.
pub(crate) async fn discover_with<M, D, Fut>(
    out: tokio::sync::mpsc::Sender<Option<Upnp>>,
    target: &str,
    matcher: M,
    discover_devices: D,
) where
    M: Fn(&RootDevice, &UpnpService) -> Option<Upnp>,
    D: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<MaybeRootDevice>, P2pError>>,
{
    let devs = match discover_devices(target.to_owned()).await {
        Ok(devs) => devs,
        Err(_) => {
            let _ = out.send(None).await;
            return;
        }
    };

    for maybe in &devs {
        let Some(ref root) = maybe.root else {
            continue;
        };
        for svc in &root.services {
            let Some(candidate) = matcher(root, svc) else {
                continue;
            };
            match candidate.client.get_nat_rsip_status().await {
                Ok((_, true)) => {
                    let _ = out.send(Some(candidate)).await;
                    return;
                }
                _ => continue,
            }
        }
    }
    let _ = out.send(None).await;
}

async fn ssdp_discover_devices(target: String) -> Result<Vec<MaybeRootDevice>, P2pError> {
    let sock = UdpSocket::bind("0.0.0.0:0").await?;
    let req = format!(
        "M-SEARCH * HTTP/1.1\r\n\
         HOST: 239.255.255.250:1900\r\n\
         MAN: \"ssdp:discover\"\r\n\
         MX: 2\r\n\
         ST: {target}\r\n\r\n"
    );
    sock.send_to(req.as_bytes(), SocketAddr::V4(SSDP_MULTICAST))
        .await?;

    let mut locations = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut buf = [0u8; 4096];

    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        match tokio::time::timeout(rem, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, _))) => {
                let msg = String::from_utf8_lossy(&buf[..n]);
                for line in msg.lines() {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("location") {
                            let loc = v.trim().to_owned();
                            if !loc.is_empty() && !locations.contains(&loc) {
                                locations.push(loc);
                            }
                        }
                    }
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }

    let mut out = Vec::new();
    for loc in locations {
        if let Ok(root) = fetch_root_device(&loc).await {
            out.push(MaybeRootDevice { root: Some(root) });
        }
    }
    Ok(out)
}

async fn fetch_root_device(location: &str) -> Result<RootDevice, P2pError> {
    let (host_port, path) = parse_http_url(location)
        .ok_or_else(|| P2pError::other(format!("invalid UPnP location URL: {location}")))?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host_port}\r\nConnection: close\r\n\r\n");

    let raw = tokio::time::timeout(SOAP_REQUEST_TIMEOUT, async {
        let mut stream = TcpStream::connect(&host_port).await?;
        stream.write_all(req.as_bytes()).await?;
        let mut resp = Vec::new();
        stream.take(512 * 1024).read_to_end(&mut resp).await?;
        Ok::<Vec<u8>, std::io::Error>(resp)
    })
    .await
    .map_err(|_| P2pError::other("UPnP device fetch timed out"))??;

    let text = String::from_utf8_lossy(&raw);
    let body = text.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or(&text);

    let base_url =
        extract_xml_tag(body, "URLBase").unwrap_or_else(|| format!("http://{host_port}"));
    let services = parse_services(body);
    Ok(RootDevice {
        host_port,
        base_url,
        services,
    })
}

fn parse_http_url(url: &str) -> Option<(String, String)> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("HTTP://"))?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host_port.is_empty() {
        return None;
    }
    let host_port = if host_port.contains(':') {
        host_port.to_owned()
    } else {
        format!("{host_port}:80")
    };
    Some((host_port, path.to_owned()))
}

fn resolve_control_url(dev: &RootDevice, control_url: &str) -> Option<(String, String)> {
    if control_url.starts_with("http://") || control_url.starts_with("HTTP://") {
        return parse_http_url(control_url);
    }
    let (host_port, _) =
        parse_http_url(&dev.base_url).unwrap_or_else(|| (dev.host_port.clone(), "/".to_owned()));
    let path = if control_url.starts_with('/') {
        control_url.to_owned()
    } else {
        format!("/{control_url}")
    };
    Some((host_port, path))
}

fn parse_services(xml: &str) -> Vec<UpnpService> {
    let mut services = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<service>") {
        let after = &rest[start + "<service>".len()..];
        let Some(end) = after.find("</service>") else {
            break;
        };
        let block = &after[..end];
        if let (Some(st), Some(ctrl)) = (
            extract_xml_tag(block, "serviceType"),
            extract_xml_tag(block, "controlURL"),
        ) {
            services.push(UpnpService {
                service_type: st,
                control_url: ctrl,
            });
        }
        rest = &after[end + "</service>".len()..];
    }
    services
}

fn extract_xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    Some(xml[start..start + end].trim().to_owned())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port of Go `TestDiscoverSendsResultOnSearchError` (`p2p/legacy/nat/natupnp_discover_test.go`).
    #[tokio::test]
    async fn discover_sends_result_on_search_error() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        tokio::spawn(async move {
            discover_with(
                tx,
                "urn:test",
                |_, _| None,
                |_| async { Err(P2pError::other("search failed")) },
            )
            .await;
        });

        let result = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("no result handed back after the device search failed")
            .expect("channel closed without sending result");
        assert!(result.is_none(), "got a gateway from a failed search");
    }
}
