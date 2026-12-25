//! Only the Electron parent can change private listeners. The desktop owner always
//! stays on loopback, including when LAN and Tailscale are enabled together.
use super::*;
use axum::http::header;
use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;
use tokio::{sync::watch, task::JoinHandle};

#[derive(Default, Deserialize, Clone, PartialEq)]
pub struct Routes {
    addresses: BTreeSet<Ipv4Addr>,
    serve: Option<String>,
    available: bool,
}

pub struct Direct(watch::Sender<Routes>);

impl Default for Direct {
    fn default() -> Self {
        Self(watch::Sender::new(Routes::default()))
    }
}

impl Routes {
    pub(crate) fn private(addresses: Vec<Ipv4Addr>, all: bool) -> Result<Self> {
        let mut value = Self {
            addresses: addresses.into_iter().collect(),
            ..Self::default()
        };
        value.restrict(true, None);
        ensure!(
            all || !value.addresses.is_empty(),
            "Choose a private LAN or Tailscale address assigned to this machine"
        );
        Ok(value)
    }
    fn restrict(&mut self, network: bool, serve_port: Option<u16>) {
        self.addresses
            .retain(|ip| network && (ip.is_private() || tailnet(*ip)));
        if self.addresses.len() > 16 {
            self.addresses.clear();
        }
        self.serve = self.serve.take().and_then(|s| {
            let url = url::Url::parse(&s).ok()?;
            (serve_port.is_some()
                && url.port_or_known_default() == serve_port
                && url.host_str()?.ends_with(".ts.net")
                && url.scheme() == "https"
                && url.origin().ascii_serialization() == s)
                .then_some(s)
        });
        self.available &= self.serve.is_some();
    }
}

fn tailnet(ip: Ipv4Addr) -> bool {
    matches!(ip.octets(), [100, 64..=127, _, _])
}

impl Direct {
    pub fn accepts(&self, ip: Ipv4Addr) -> bool {
        self.0.borrow().addresses.contains(&ip)
    }

    pub fn serves(&self, host: &str) -> bool {
        self.0
            .borrow()
            .serve
            .as_deref()
            .and_then(|url| url.strip_prefix("https://"))
            == Some(host)
    }

    // Stopping a TCP listener leaves upgraded WebSockets alive.
    pub fn removed(
        &self,
        headers: &axum::http::HeaderMap,
    ) -> impl Future<Output = ()> + Send + use<> {
        let mut changes = self.0.subscribe();
        let host = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default();
        let ip = headers
            .get("x-forwarded-proto")
            .filter(|v| *v == "http")
            .and_then(|_| host.parse::<std::net::SocketAddrV4>().ok())
            .map(|addr| *addr.ip());
        let serve = self.serves(host).then(|| format!("https://{host}"));
        async move {
            if ip.is_none() && serve.is_none() {
                return std::future::pending().await;
            }
            let _ = changes
                .wait_for(|routes| {
                    ip.is_some_and(|ip| !routes.addresses.contains(&ip))
                        || (serve.is_some() && routes.serve != serve)
                })
                .await;
        }
    }

    pub fn endpoints(&self, port: u16) -> Value {
        let routes = self.0.borrow();
        let mut endpoints = routes
            .addresses
            .iter()
            .map(|ip| {
                json!({
                    "kind":if tailnet(*ip) {"tailnet"} else {"lan"},
                    "httpBaseUrl":format!("http://{ip}:{port}")
                })
            })
            .collect::<Vec<_>>();
        if routes.available {
            endpoints.push(json!({"kind":"tailnet","httpBaseUrl":routes.serve}));
        }
        Value::Array(endpoints)
    }
}

pub async fn monitor(
    app: App,
    port: u16,
    mut rx: watch::Receiver<Routes>,
    network: bool,
    serve_port: Option<u16>,
) {
    let mut listeners = BTreeMap::<Ipv4Addr, JoinHandle<()>>::new();
    loop {
        let mut next = rx.borrow_and_update().clone();
        next.restrict(network, serve_port);
        listeners.retain(|ip, handle| {
            if !next.addresses.contains(ip) {
                handle.abort();
                return false;
            }
            !handle.is_finished()
        });
        let mut retry = false;
        for &ip in &next.addresses {
            if listeners.contains_key(&ip) {
                continue;
            }
            let Ok(listener) = TcpListener::bind((ip, port)).await else {
                retry = true;
                continue;
            };
            let router = routes(app.clone(), port, None, Some(ip));
            listeners.insert(
                ip,
                tokio::spawn(async move {
                    let _ = axum::serve(listener, router).await;
                }),
            );
        }
        next.addresses.retain(|ip| listeners.contains_key(ip));
        let changed = app.direct.0.send_if_modified(|current| {
            if *current == next {
                return false;
            }
            *current = next;
            true
        });
        if changed && app.settings.events.receiver_count() > 0 {
            let _ = app.settings.events.send(Arc::new(json!({
                "version":1,"type":"snapshot","config":app.configuration()
            })));
        }
        tokio::select! {
            _=tokio::time::sleep(std::time::Duration::from_secs(10)), if retry =>{},
            result=rx.changed()=>if result.is_err() {break},
        }
    }
    app.direct.0.send_replace(Routes::default());
    for handle in listeners.into_values() {
        handle.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn private_routes_require_the_corresponding_desktop_settings() {
        let mut routes = Routes {
            addresses: [
                "127.0.0.1",
                "0.0.0.0",
                "192.168.1.3",
                "100.65.2.1",
                "100.128.0.1",
                "169.254.1.1",
                "8.8.8.8",
            ]
            .map(|s| s.parse().unwrap())
            .into(),
            serve: Some("https://mac.cadre.ts.net:8443".into()),
            available: true,
        };
        routes.restrict(true, Some(8443));
        assert_eq!(routes.addresses.len(), 2);
        let direct = Direct(watch::Sender::new(routes.clone()));
        assert!(direct.serves("mac.cadre.ts.net:8443"));
        assert!(!direct.serves("other.cadre.ts.net:8443"));
        assert_eq!(direct.endpoints(4775).as_array().unwrap().len(), 3);
        routes.restrict(false, Some(443));
        assert!(routes.addresses.is_empty() && routes.serve.is_none());
        for host in [
            "https://foo.ts.net.example",
            "https://foo.ts.net/path",
            "http://foo.ts.net",
            "https://user@foo.ts.net",
        ] {
            routes.serve = Some(host.into());
            routes.restrict(false, Some(443));
            assert!(routes.serve.is_none())
        }
    }
}
