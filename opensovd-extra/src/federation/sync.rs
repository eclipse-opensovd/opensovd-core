// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! The entities of the upstreams in the topology.

use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::future::join_all;
use opensovd_core::EntityOwner;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::{Federation, TARGET};

/// The shortest time between two refreshes that unknown entities trigger. A
/// client that asks for ids that do not exist must not turn every request
/// into a request to every upstream, so one refresh answers for all
/// requests in this time. A few seconds is short enough for a client that
/// waits for an entity that an upstream has just added to find it with its
/// next try.
pub(super) const UNKNOWN_REFRESH_INTERVAL: Duration = Duration::from_secs(5);

impl Federation {
    /// Takes the entities of all upstreams into the topology, as is done at
    /// start and then at refreshes. An upstream that cannot be asked keeps
    /// the entities it has in the topology, so that they stay listed while it
    /// is down and requests into them answer 504.
    ///
    /// The server's own entities win over those of upstreams, and the
    /// upstreams in the order they were given win over each other, so an
    /// entity with an id that is taken is skipped.
    pub async fn sync(&self) {
        let mut refreshed = self.refreshed.lock().await;
        self.refresh_all().await;
        *refreshed = Some(Instant::now());
    }

    /// Runs [`Self::sync`] every `interval` until the federation is dropped
    /// or the returned task is aborted.
    pub fn refresh_every(self: &Arc<Self>, interval: Duration) -> JoinHandle<()> {
        let federation = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(interval);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticks.tick().await;
            loop {
                ticks.tick().await;
                if !refresh_of(&federation).await {
                    break;
                }
            }
        })
    }

    /// Takes the entities of all upstreams into the topology again, unless
    /// that was done in the last [`UNKNOWN_REFRESH_INTERVAL`]. Concurrent
    /// requests wait for the one that refreshes and then find the result.
    pub(super) async fn refresh_for_unknown(&self) {
        let mut refreshed = self.refreshed.lock().await;
        if refreshed.is_some_and(|at| at.elapsed() < self.unknown_refresh_interval) {
            return;
        }
        self.refresh_all().await;
        *refreshed = Some(Instant::now());
    }

    async fn refresh_all(&self) {
        let upstreams: Vec<_> = self.entity_upstreams().collect();
        let answers = join_all(upstreams.iter().map(|upstream| upstream.entities())).await;
        let mut fetched = Vec::new();
        let mut topology = self.topology.write().await;
        for (upstream, answer) in upstreams.into_iter().zip(answers) {
            match answer {
                Ok(entities) => {
                    topology.remove_owner_entities(&upstream.id);
                    fetched.push((upstream, entities));
                }
                Err(error) => tracing::warn!(
                    target: TARGET,
                    upstream = %upstream.id,
                    %error,
                    "Could not get the entities of the upstream, keeping the ones it had"
                ),
            }
        }
        // after all removals, so that an upstream earlier in the order gets
        // an id that a later one held before
        for (upstream, entities) in fetched {
            let sync = topology.add_owner_entities(&upstream.id, entities);
            for collision in sync.collisions {
                let holder = collision
                    .holder
                    .as_deref()
                    .map_or_else(|| "this server".to_owned(), str::to_owned);
                tracing::warn!(
                    target: TARGET,
                    owner = %upstream.id,
                    %holder,
                    "Skipped {}: its id is taken",
                    collision.entity
                );
            }
            for entity in sync.rejected {
                tracing::warn!(
                    target: TARGET,
                    owner = %upstream.id,
                    "Skipped {entity}: its id is not valid"
                );
            }
        }
    }
}

/// Refreshes the federation `weak` points to, unless it is gone.
async fn refresh_of(weak: &Weak<Federation>) -> bool {
    let Some(federation) = weak.upgrade() else {
        return false;
    };
    federation.sync().await;
    true
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::Mutex;

    use bytes::Bytes;
    use http_body_util::Full;
    use opensovd_core::{Component, EntityRef, Topology};

    use super::*;
    use crate::federation::{ForwardRoute, Upstream};

    /// What a fake upstream answers to its lists.
    #[derive(Clone, Default)]
    struct Fake {
        components: Arc<Mutex<Vec<&'static str>>>,
        apps: Arc<Mutex<Vec<&'static str>>>,
        status: Arc<Mutex<Option<u16>>>,
        garbage: Arc<Mutex<bool>>,
        list_requests: Arc<Mutex<usize>>,
    }

    impl Fake {
        fn with(components: &[&'static str]) -> Self {
            let fake = Self::default();
            fake.set(components);
            fake
        }

        fn set(&self, components: &[&'static str]) {
            *self.components.lock().unwrap() = components.to_vec();
        }

        fn upstream(&self) -> Upstream {
            let fake = self.clone();
            Upstream::new(tower::service_fn(
                move |request: crate::federation::Request| {
                    let fake = fake.clone();
                    async move {
                        let (status, body) = fake.answer(request.uri().path());
                        Ok::<_, Infallible>(
                            http::Response::builder()
                                .status(status)
                                .body(Full::new(Bytes::from(body)))
                                .unwrap(),
                        )
                    }
                },
            ))
        }

        fn answer(&self, path: &str) -> (u16, String) {
            if let Some(status) = *self.status.lock().unwrap() {
                return (status, "{}".to_owned());
            }
            if *self.garbage.lock().unwrap() {
                return (200, "not json".to_owned());
            }
            let ids = match path {
                "/components" => {
                    let mut count = self.list_requests.lock().unwrap();
                    *count = count.saturating_add(1);
                    self.components.lock().unwrap().clone()
                }
                "/apps" => self.apps.lock().unwrap().clone(),
                _ => return (404, "{}".to_owned()),
            };
            let items: Vec<_> = ids
                .iter()
                .map(|id| format!(r#"{{"id":"{id}","name":"N {id}","href":"http://x/{id}"}}"#))
                .collect();
            (200, format!(r#"{{"items":[{}]}}"#, items.join(",")))
        }
    }

    fn federation(topology: &Topology, upstreams: &[&Fake]) -> Federation {
        let upstreams = upstreams
            .iter()
            .enumerate()
            .map(|(index, fake)| match index {
                0 => fake.upstream(),
                _ => fake.upstream().routes([ForwardRoute::Entities]),
            })
            .collect();
        Federation::new(upstreams, topology.clone()).unwrap()
    }

    async fn owner_of(topology: &Topology, id: &str) -> Option<String> {
        let topology = topology.read().await;
        let owner = topology.owner_of(&EntityRef::component(id)).ok()?;
        owner.map(str::to_owned)
    }

    async fn ids_of(topology: &Topology, owner: &str) -> Vec<String> {
        let topology = topology.read().await;
        let mut ids: Vec<_> = topology
            .entities_of_owner(owner)
            .map(|entity| entity.id().to_owned())
            .collect();
        ids.sort();
        ids
    }

    #[tokio::test]
    async fn sync_records_the_entities_of_each_upstream_as_remote() {
        let topology = Topology::new();
        topology
            .write()
            .await
            .add_component(Component::new("local", "Local"));
        let (first, second) = (Fake::with(&["a", "b"]), Fake::with(&["c"]));
        second.apps.lock().unwrap().push("app");

        federation(&topology, &[&first, &second]).sync().await;

        assert_eq!(owner_of(&topology, "local").await, None);
        assert_eq!(ids_of(&topology, "upstream-0").await, ["a", "b"]);
        assert_eq!(ids_of(&topology, "upstream-1").await, ["app", "c"]);
        let topology = topology.read().await;
        assert_eq!(topology.get_component("a").unwrap().name(), "N a");
        assert_eq!(
            topology.owner_of(&EntityRef::app("app")).unwrap(),
            Some("upstream-1")
        );
    }

    #[tokio::test]
    async fn a_refresh_replaces_the_entities_of_the_owner() {
        let topology = Topology::new();
        let (first, second) = (Fake::with(&["a", "b"]), Fake::with(&["c"]));
        let federation = federation(&topology, &[&first, &second]);
        federation.sync().await;

        first.set(&["b", "d"]);
        federation.sync().await;

        assert_eq!(ids_of(&topology, "upstream-0").await, ["b", "d"]);
        assert_eq!(ids_of(&topology, "upstream-1").await, ["c"]);
        assert!(topology.read().await.get_component("a").is_err());
    }

    #[tokio::test]
    async fn an_upstream_that_fails_keeps_its_entities() {
        let topology = Topology::new();
        let (first, second) = (Fake::with(&["a"]), Fake::with(&["b"]));
        let federation = federation(&topology, &[&first, &second]);
        federation.sync().await;

        first.set(&["changed"]);
        *first.status.lock().unwrap() = Some(503);
        second.set(&["b2"]);
        federation.sync().await;
        assert_eq!(ids_of(&topology, "upstream-0").await, ["a"]);
        assert_eq!(ids_of(&topology, "upstream-1").await, ["b2"]);

        *first.status.lock().unwrap() = None;
        *first.garbage.lock().unwrap() = true;
        federation.sync().await;
        assert_eq!(ids_of(&topology, "upstream-0").await, ["a"]);

        *first.garbage.lock().unwrap() = false;
        federation.sync().await;
        assert_eq!(ids_of(&topology, "upstream-0").await, ["changed"]);
    }

    #[tokio::test]
    async fn the_server_wins_and_then_the_upstreams_in_order() {
        let topology = Topology::new();
        topology
            .write()
            .await
            .add_component(Component::new("mine", "Mine"));
        let (first, second) = (
            Fake::with(&["mine", "shared"]),
            Fake::with(&["shared", "own"]),
        );
        let federation = federation(&topology, &[&first, &second]);

        federation.sync().await;

        assert_eq!(owner_of(&topology, "mine").await, None);
        assert_eq!(
            owner_of(&topology, "shared").await.as_deref(),
            Some("upstream-0")
        );
        assert_eq!(
            owner_of(&topology, "own").await.as_deref(),
            Some("upstream-1")
        );
        assert_eq!(
            topology.read().await.get_component("mine").unwrap().name(),
            "Mine"
        );
    }

    #[tokio::test]
    async fn an_earlier_upstream_takes_an_id_a_later_one_held() {
        let topology = Topology::new();
        let (first, second) = (Fake::with(&[]), Fake::with(&["shared"]));
        let federation = federation(&topology, &[&first, &second]);
        federation.sync().await;
        assert_eq!(
            owner_of(&topology, "shared").await.as_deref(),
            Some("upstream-1")
        );

        first.set(&["shared"]);
        federation.sync().await;

        assert_eq!(
            owner_of(&topology, "shared").await.as_deref(),
            Some("upstream-0")
        );
        assert_eq!(ids_of(&topology, "upstream-1").await.len(), 0);
    }

    fn refreshes(fake: &Fake) -> usize {
        *fake.list_requests.lock().unwrap()
    }

    #[tokio::test]
    async fn an_unknown_entity_triggers_one_refresh_in_the_interval() {
        let topology = Topology::new();
        let first = Fake::with(&["a"]);
        let federation = federation(&topology, &[&first]);
        federation.sync().await;
        assert_eq!(refreshes(&first), 1);

        first.set(&["a", "late"]);
        for _ in 0..3 {
            federation.refresh_for_unknown().await;
        }
        assert_eq!(refreshes(&first), 1, "synced just now");
        assert!(topology.read().await.get_component("late").is_err());
    }

    #[tokio::test]
    async fn an_unknown_entity_finds_what_an_upstream_added_since() {
        let topology = Topology::new();
        let first = Fake::with(&["a"]);
        let mut federation = federation(&topology, &[&first]);
        federation.unknown_refresh_interval = Duration::ZERO;
        federation.sync().await;

        first.set(&["a", "late"]);
        let owner = federation
            .upstream_of(&EntityRef::component("late"))
            .await
            .map(|upstream| upstream.id().to_owned());

        assert_eq!(owner.as_deref(), Some("upstream-0"));
        assert_eq!(refreshes(&first), 2);
    }

    #[tokio::test]
    async fn a_request_goes_to_the_owner_the_topology_names() {
        let topology = Topology::new();
        topology
            .write()
            .await
            .add_component(Component::new("mine", "Mine"));
        let (first, second) = (Fake::with(&["a"]), Fake::with(&["b"]));
        let federation = federation(&topology, &[&first, &second]);
        federation.sync().await;
        let owner = |id: &'static str| {
            let federation = &federation;
            async move {
                let upstream = federation.upstream_of(&EntityRef::component(id)).await;
                upstream.map(|upstream| upstream.id().to_owned())
            }
        };

        assert_eq!(owner("a").await.as_deref(), Some("upstream-0"));
        assert_eq!(owner("b").await.as_deref(), Some("upstream-1"));
        assert_eq!(owner("mine").await, None);
        assert_eq!(owner("unknown").await, None);
    }
}
