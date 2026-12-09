// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

use std::sync::Mutex;

use opensovd_server::Topology;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::*;

const GATEWAY: &str = "gw._sovd._tcp.local.";
const SERVER: &str = "x._sovd._tcp.local.";

impl Events for mpsc::UnboundedReceiver<BrowseEvent> {
    fn next(&mut self) -> impl Future<Output = Option<BrowseEvent>> + Send {
        self.recv()
    }
}

fn ms(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

/// How long a probe of a server takes, and whether it succeeds, by the
/// server and the number of probes of its name before.
type Outcome = dyn Fn(&DiscoveredServer, usize) -> (Duration, bool) + Send + Sync;

/// Discovery with servers that are not there but probed as `outcome`
/// says. Nothing in it does I/O, so a test that waits to see that nothing
/// happens runs on a paused clock, which only moves on once every task
/// waits for it.
struct Harness {
    events: mpsc::UnboundedSender<BrowseEvent>,
    federation: Arc<Federation>,
    calls: Arc<Mutex<Vec<DiscoveredServer>>>,
    task: JoinHandle<()>,
}

impl Harness {
    fn start(
        outcome: impl Fn(&DiscoveredServer, usize) -> (Duration, bool) + Send + Sync + 'static,
    ) -> Self {
        let outcome: Arc<Outcome> = Arc::new(outcome);
        let calls = Arc::new(Mutex::new(Vec::<DiscoveredServer>::new()));
        let probe_calls = Arc::clone(&calls);
        let probe: Probe = Arc::new(move |server: DiscoveredServer, _| -> ProbeFuture {
            let before = {
                let mut calls = probe_calls.lock().unwrap();
                let before = calls
                    .iter()
                    .filter(|call| call.fullname == server.fullname)
                    .count();
                calls.push(server.clone());
                before
            };
            let (delay, ok) = outcome(&server, before);
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                if server.port == 0 {
                    return Err(Unusable("port 0".to_owned()).into());
                }
                anyhow::ensure!(ok, "{} does not answer", server.fullname);
                let api: Uri = format!("http://192.0.2.1:{}/sovd/v1", server.port).parse()?;
                let proxy = UpstreamProxy::new(&api, Duration::from_secs(1))?;
                Ok((api, Upstream::new(proxy.into_service())))
            })
        });
        let own: OwnEndpoint = Arc::new(|endpoint| {
            endpoint.port() == 1
                && ["192.0.2.10", "192.0.2.11"]
                    .iter()
                    .any(|ip| endpoint.ip() == ip.parse::<IpAddr>().unwrap())
        });
        let federation = Arc::new(Federation::new(Vec::new(), Topology::default()).unwrap());
        let pace = Pace {
            first_retry: ms(20),
            last_retry: ms(80),
        };
        let timeouts = Timeouts {
            connect: Duration::from_secs(1),
            discovery: Duration::from_secs(1),
            request: None,
        };
        let state = State::new(Arc::clone(&federation), Some(own), timeouts, probe, pace);
        let (events, receiver) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(receiver, state));
        Self {
            events,
            federation,
            calls,
            task,
        }
    }

    fn send(&self, event: BrowseEvent) {
        self.events.send(event).unwrap();
    }

    fn calls(&self) -> Vec<DiscoveredServer> {
        self.calls.lock().unwrap().clone()
    }

    /// Whether `name` was added, which removes it.
    fn take(&self, name: &str) -> bool {
        self.federation.remove_discovered(name)
    }

    /// Whether `name` is added within a while, which removes it.
    async fn takes(&self, name: &str) -> bool {
        eventually(|| self.take(name)).await
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Whether `condition` holds within a while.
async fn eventually(mut condition: impl FnMut() -> bool) -> bool {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !condition() {
            tokio::time::sleep(ms(5)).await;
        }
    })
    .await
    .is_ok()
}

fn server(fullname: &str, port: u16) -> DiscoveredServer {
    DiscoveredServer::new(fullname, port)
}

fn at(fullname: &str, port: u16, ip: &str) -> DiscoveredServer {
    let mut server = server(fullname, port);
    server.addresses.push(ip.parse().unwrap());
    server
}

#[tokio::test]
async fn the_own_announcement_is_skipped() {
    let harness = Harness::start(|_, _| (Duration::ZERO, true));

    harness.send(BrowseEvent::Resolved(at(GATEWAY, 1, "192.0.2.10")));
    harness.send(BrowseEvent::Resolved(server(SERVER, 2)));

    assert!(harness.takes(SERVER).await);
    assert_eq!(harness.calls(), [server(SERVER, 2)]);
    assert!(!harness.take(GATEWAY));
}

#[tokio::test]
async fn a_multihomed_gateway_is_skipped_without_hiding_a_peer_with_the_same_name() {
    let harness = Harness::start(|_, _| (Duration::ZERO, true));
    let renamed = "gw (2)._sovd._tcp.local.";
    harness.send(BrowseEvent::Resolved(at(renamed, 1, "192.0.2.10")));
    harness.send(BrowseEvent::Resolved(at(GATEWAY, 1, "192.0.2.11")));
    let peer = at(GATEWAY, 1, "192.0.2.20");
    harness.send(BrowseEvent::Resolved(peer.clone()));

    assert!(harness.takes(GATEWAY).await);
    assert_eq!(harness.calls(), [peer]);
    assert!(!harness.take(renamed));
}

#[tokio::test(start_paused = true)]
async fn a_removal_cancels_the_probe_under_way() {
    let harness = Harness::start(|_, _| (ms(100), true));
    harness.send(BrowseEvent::Resolved(server(SERVER, 1)));
    assert!(eventually(|| !harness.calls().is_empty()).await);

    harness.send(BrowseEvent::Removed(SERVER.to_owned()));
    tokio::time::sleep(ms(300)).await;

    assert!(!harness.take(SERVER));
    assert_eq!(harness.calls().len(), 1);
}

#[tokio::test]
async fn a_slow_probe_does_not_delay_other_removals() {
    let harness = Harness::start(|server, _| {
        if server.port == 1 {
            (Duration::ZERO, true)
        } else {
            (Duration::from_secs(30), true)
        }
    });
    harness.send(BrowseEvent::Resolved(server(SERVER, 1)));
    assert!(eventually(|| !harness.calls().is_empty()).await);
    // A second probe starts while the first registration is available.
    harness.send(BrowseEvent::Resolved(server("slow._sovd._tcp.local.", 2)));
    assert!(eventually(|| harness.calls().len() == 2).await);
    harness.send(BrowseEvent::Removed(SERVER.to_owned()));
    // A following event is processed after the removal.
    harness.send(BrowseEvent::Resolved(server("fast._sovd._tcp.local.", 1)));
    assert!(harness.takes("fast._sovd._tcp.local.").await);
    assert!(!harness.take(SERVER));
}

#[tokio::test]
async fn a_failed_changed_announcement_removes_the_old_upstream() {
    for port in [0, 2] {
        let federation = Arc::new(Federation::new(Vec::new(), Topology::default()).unwrap());
        let probe: Probe = Arc::new(|server, _| {
            Box::pin(async move {
                if server.port == 0 {
                    return Err(Unusable("unusable".to_owned()).into());
                }
                anyhow::bail!("probe failed")
            })
        });
        let timeouts = Timeouts {
            connect: Duration::from_secs(1),
            discovery: Duration::from_secs(1),
            request: None,
        };
        let mut state = State::new(
            Arc::clone(&federation),
            None,
            timeouts,
            probe,
            Pace::DEFAULT,
        );
        let old = server(SERVER, 1);
        let api: Uri = "http://192.0.2.1:1/sovd/v1".parse().unwrap();
        let proxy = UpstreamProxy::new(&api, Duration::from_secs(1)).unwrap();
        federation.add_discovered(SERVER, Upstream::new(proxy.into_service()));
        state.known.insert(SERVER.to_owned(), old);

        state.event(BrowseEvent::Resolved(server(SERVER, port)));
        let done = state.probes.join_next().await.unwrap().unwrap();
        state.probed(done);
        assert!(!federation.remove_discovered(SERVER), "port {port}");
        assert!(!state.known.contains_key(SERVER));
    }
}

#[tokio::test]
async fn a_newer_announcement_replaces_the_probe_under_way() {
    // The old announcement would be usable, the new one is not.
    let harness = Harness::start(|server, _| (ms(100), server.port == 1));
    harness.send(BrowseEvent::Resolved(server(SERVER, 1)));
    assert!(eventually(|| !harness.calls().is_empty()).await);

    harness.send(BrowseEvent::Resolved(server(SERVER, 2)));
    assert!(
        eventually(|| harness.calls().len() > 2).await,
        "the new announcement is probed again"
    );

    assert!(!harness.take(SERVER));
    assert!(harness.calls().iter().skip(1).all(|call| call.port == 2));
}

#[tokio::test]
async fn an_announcement_returning_to_the_known_server_cancels_a_newer_probe() {
    let federation = Arc::new(Federation::new(Vec::new(), Topology::default()).unwrap());
    let probe: Probe = Arc::new(|_, _| Box::pin(std::future::pending()));
    let timeouts = Timeouts {
        connect: Duration::from_secs(1),
        discovery: Duration::from_secs(1),
        request: None,
    };
    let mut state = State::new(
        Arc::clone(&federation),
        None,
        timeouts,
        probe,
        Pace::DEFAULT,
    );
    let original = server(SERVER, 1);
    let api: Uri = "http://192.0.2.1:1/sovd/v1".parse().unwrap();
    let proxy = UpstreamProxy::new(&api, Duration::from_secs(1)).unwrap();
    federation.add_discovered(SERVER, Upstream::new(proxy.into_service()));
    state.known.insert(SERVER.to_owned(), original.clone());

    state.event(BrowseEvent::Resolved(server(SERVER, 2)));
    let seq = state.pending.get(SERVER).unwrap().seq;
    state.event(BrowseEvent::Resolved(original.clone()));

    assert!(!state.pending.contains_key(SERVER));
    // Even a result already queued before cancellation is ignored.
    let proxy = UpstreamProxy::new(&api, Duration::from_secs(1)).unwrap();
    state.probed(Probed {
        name: SERVER.to_owned(),
        seq,
        server: server(SERVER, 2),
        result: Ok((api, Upstream::new(proxy.into_service()))),
    });
    assert_eq!(state.known.get(SERVER), Some(&original));
    assert!(federation.remove_discovered(SERVER));
}

#[tokio::test(start_paused = true)]
async fn a_failed_probe_is_retried_until_it_succeeds() {
    let harness = Harness::start(|_, before| (Duration::ZERO, before >= 3));
    let started = tokio::time::Instant::now();

    harness.send(BrowseEvent::Resolved(server(SERVER, 1)));

    assert!(harness.takes(SERVER).await);
    assert_eq!(harness.calls().len(), 4);
    // 20, 40 and 80 ms between the probes.
    assert!(started.elapsed() >= ms(140));
}

#[tokio::test(start_paused = true)]
async fn a_removal_ends_the_retries() {
    let harness = Harness::start(|_, _| (Duration::ZERO, false));
    harness.send(BrowseEvent::Resolved(server(SERVER, 1)));
    assert!(eventually(|| harness.calls().len() >= 2).await);

    harness.send(BrowseEvent::Removed(SERVER.to_owned()));
    tokio::time::sleep(ms(50)).await;
    let probed = harness.calls().len();
    tokio::time::sleep(ms(300)).await;

    assert_eq!(harness.calls().len(), probed);
    assert!(!harness.take(SERVER));
}

#[tokio::test(start_paused = true)]
async fn an_unusable_announcement_is_not_probed_again_until_it_changes() {
    let harness = Harness::start(|_, _| (Duration::ZERO, true));
    harness.send(BrowseEvent::Resolved(server(SERVER, 0)));
    assert!(eventually(|| !harness.calls().is_empty()).await);
    tokio::time::sleep(ms(200)).await;
    assert_eq!(harness.calls().len(), 1);

    harness.send(BrowseEvent::Resolved(server(SERVER, 0)));
    tokio::time::sleep(ms(50)).await;
    assert_eq!(harness.calls().len(), 1);

    harness.send(BrowseEvent::Resolved(server(SERVER, 1)));

    assert!(harness.takes(SERVER).await);
    assert_eq!(harness.calls(), [server(SERVER, 0), server(SERVER, 1)]);
}

#[tokio::test(start_paused = true)]
async fn removing_an_unusable_announcement_allows_it_to_be_probed_again() {
    let harness = Harness::start(|_, _| (Duration::ZERO, true));
    harness.send(BrowseEvent::Resolved(server(SERVER, 0)));
    assert!(eventually(|| !harness.calls().is_empty()).await);
    tokio::time::sleep(ms(50)).await;

    harness.send(BrowseEvent::Removed(SERVER.to_owned()));
    harness.send(BrowseEvent::Resolved(server(SERVER, 0)));

    assert!(eventually(|| harness.calls().len() == 2).await);
}

#[test]
fn the_wait_between_probes_doubles_up_to_a_minute() {
    let pace = Pace::DEFAULT;
    let mut waited = Duration::ZERO;
    let waits: Vec<u64> = (0..9)
        .map(|_| {
            waited = pace.retry(waited);
            waited.as_secs()
        })
        .collect();
    assert_eq!(waits, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
}

#[tokio::test]
async fn the_scheme_of_the_accessurl_is_case_insensitive() {
    let timeouts = Timeouts {
        connect: Duration::from_secs(1),
        discovery: Duration::from_secs(1),
        request: None,
    };
    let mut found = server(SERVER, 1);
    found.access_url = Some("HTTP://h.local:1/sovd".to_owned());
    let error = upstream(&found, timeouts).await.err().unwrap();
    assert!(
        format!("{error:#}").contains("no usable address"),
        "{error:#}"
    );

    found.access_url = Some("https://h.local:1/sovd".to_owned());
    let error = upstream(&found, timeouts).await.err().unwrap();
    assert!(format!("{error:#}").contains("only http"), "{error:#}");
    assert!(error.downcast_ref::<Unusable>().is_some());
}

#[test]
fn ipv4_is_preferred_and_link_local_ipv6_skipped() {
    let ips = |ips: &[&str]| -> Vec<IpAddr> { ips.iter().map(|ip| ip.parse().unwrap()).collect() };

    assert_eq!(
        addresses(&ips(&["2001:db8::1", "192.0.2.2", "192.0.2.1"])),
        ips(&["192.0.2.2", "192.0.2.1", "2001:db8::1"])
    );
    assert_eq!(
        addresses(&ips(&["fe80::1", "2001:db8::1"])),
        ips(&["2001:db8::1"])
    );
    assert_eq!(addresses(&ips(&["fe80::1", "0.0.0.0"])), ips(&[]));
}

#[tokio::test]
async fn the_next_address_is_tried_when_the_preferred_one_does_not_answer() {
    let listener = tokio::net::TcpListener::bind("[::1]:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 1024];
        let _ = stream.read(&mut request).await.unwrap();
        let body = r#"{"sovd_info":[{"base_uri":"/sovd/v1"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    });
    let timeouts = Timeouts {
        connect: Duration::from_secs(1),
        discovery: Duration::from_secs(1),
        request: None,
    };
    let mut found = at(SERVER, port, "::1");
    found.addresses.push("127.0.0.1".parse().unwrap());
    found.access_url = Some(format!("http://h.local:{port}/sovd"));

    let (api, _) = upstream(&found, timeouts).await.unwrap();

    assert_eq!(api.to_string(), format!("http://[::1]:{port}/sovd/v1"));
}

#[tokio::test]
async fn a_probe_does_not_get_the_addresses_of_the_gateway() {
    let harness = Harness::start(|_, _| (Duration::ZERO, true));
    let mut peer = at(SERVER, 1, "192.0.2.20");
    peer.addresses.push("192.0.2.10".parse().unwrap());

    harness.send(BrowseEvent::Resolved(peer));

    assert!(harness.takes(SERVER).await);
    assert_eq!(harness.calls(), [at(SERVER, 1, "192.0.2.20")]);
}

#[tokio::test(start_paused = true)]
async fn an_announcement_that_turns_local_removes_the_upstream() {
    let harness = Harness::start(|_, _| (Duration::ZERO, true));
    harness.send(BrowseEvent::Resolved(at(SERVER, 2, "192.0.2.20")));
    assert!(eventually(|| harness.calls().len() == 1).await);
    tokio::time::sleep(ms(50)).await;

    harness.send(BrowseEvent::Resolved(at(SERVER, 1, "192.0.2.10")));
    tokio::time::sleep(ms(50)).await;

    assert!(!harness.take(SERVER));
}

#[test]
fn the_base_path_is_that_of_the_first_version() {
    let body = br#"{"sovd_info":[{"version":"1.1","base_uri":"http://h:1/sovd/v1/"},{"version":"2","base_uri":"/x"}]}"#;
    assert_eq!(base_path(body).unwrap(), "/sovd/v1");
    let body = br#"{"sovd_info":[{"version":"1.1","base_uri":"/vehicle/v15"}]}"#;
    assert_eq!(base_path(body).unwrap(), "/vehicle/v15");
    assert!(base_path(br#"{"sovd_info":[]}"#).is_err());
    assert!(base_path(b"not json").is_err());
}
