// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Which upstream owns an entity the server does not hold.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError, RwLockReadGuard, RwLockWriteGuard};

use futures::stream::{self, FuturesOrdered, StreamExt};
use http::request::Parts;
use http::{StatusCode, Uri};
use opensovd_models::discovery::EntityReference;
use opensovd_server::encode_path_segment;

use super::{DISCOVERY_TIMEOUT, Destination, Federation, TARGET, Upstream};

impl Federation {
    // A panic cannot leave the owners in a state a client depends on, as
    // they are no source of truth, so what it left is used.
    pub(super) fn owners(&self) -> RwLockReadGuard<'_, HashMap<String, Upstream>> {
        self.owners.read().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn owners_mut(&self) -> RwLockWriteGuard<'_, HashMap<String, Upstream>> {
        self.owners.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Where a request goes that names an entity the server does not hold,
    /// `id` as it stands in the path, for the client of `parts`.
    ///
    /// A single configured upstream takes it without asking. Otherwise, entities come
    /// and go at runtime, and only a look tells whose it is, one that is safe
    /// for any request. The first upstream in order that has the entity owns
    /// it, so a later one only does if every one before it answered that it
    /// lacks the entity, whatever the client's token: an id has to name the
    /// same entity for every client. An upstream before it that does not let
    /// the client look may have the entity, and answers for itself; one that
    /// failed, or did not answer in time, may have it as well, so its failure
    /// is the answer. A discovered upstream is the exception: any server on
    /// the network may announce itself, and get no token, so it owns only
    /// what it answers with success for. Configured owners are remembered for
    /// all clients; discovered owners are checked on each request.
    pub(super) async fn find_owner(
        &self,
        parts: &Parts,
        collection: &str,
        id: &str,
    ) -> Destination {
        let key = format!("{collection}/{id}");
        // Take the list and cached owner together with respect to registration
        // changes, which update both while holding the upstreams write lock.
        let (generation, all, remembered) = {
            let upstreams = self
                .upstreams
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            let generation = self.generation.load(Ordering::SeqCst);
            // Discovered owners need a fresh ordered lookup for every request.
            let remembered = self
                .owners()
                .get(&key)
                .filter(|owner| owner.discovered.is_none())
                .cloned();
            (generation, Arc::clone(&upstreams), remembered)
        };
        let candidates = Self::entity_upstreams(&all, parts);
        if let [only] = candidates.as_slice()
            && only.discovered.is_none()
        {
            return Destination::Upstream((*only).clone());
        }
        if let Some(owner) = remembered {
            return Destination::Owner(owner, key);
        }
        let Ok(uri) = format!("/{key}").parse::<Uri>() else {
            return Destination::Routes;
        };
        // All are asked at once, and answers taken in order, so that no
        // upstream after the owner is waited for.
        let mut answers: FuturesOrdered<_> = candidates
            .into_iter()
            .map(|upstream| {
                let uri = uri.clone();
                async move { (upstream, upstream.look_at(parts, uri).await) }
            })
            .collect();

        while let Some((upstream, answer)) = answers.next().await {
            let status = answer.status();
            if status.is_success() {
                let mut owners = self.owners_mut();
                // Not if upstreams changed during the look: it may have
                // asked one that is gone.
                if upstream.discovered.is_none()
                    && self.generation.load(Ordering::SeqCst) == generation
                {
                    owners.insert(key, upstream.clone());
                }
                drop(owners);
                return Destination::Upstream(upstream.clone());
            }
            // A discovered upstream may be any server on the network, which
            // may get no token, so only its success claims the entity: its
            // refusal or failure does not keep the others from having it.
            if upstream.discovered.is_some() {
                continue;
            }
            if status.is_server_error() {
                return Destination::Answer(answer);
            }
            if status != StatusCode::NOT_FOUND {
                return Destination::Upstream(upstream.clone());
            }
        }
        Destination::Routes
    }

    /// The owners of the ids in `entities` that a discovered upstream lists,
    /// nothing for one without a known owner. Checking all of them takes at
    /// most twice the longest discovery timeout; what is not checked by then
    /// has no known owner either.
    pub(super) async fn listed_owners(
        &self,
        parts: &Parts,
        collection: &str,
        entities: &[(Upstream, EntityReference)],
    ) -> HashMap<String, Option<Upstream>> {
        let ids: BTreeSet<_> = entities
            .iter()
            .filter(|(upstream, _)| upstream.discovered.is_some())
            .map(|(_, entity)| entity.id.clone())
            .collect();
        let mut owners: HashMap<_, _> = ids.iter().map(|id| (id.clone(), None)).collect();
        if ids.is_empty() {
            return owners;
        }
        let all = self.all_upstreams();
        let longest = Self::entity_upstreams(&all, parts)
            .iter()
            .map(|upstream| upstream.discovery_timeout)
            .max()
            .unwrap_or(DISCOVERY_TIMEOUT);
        let total = ids.len();
        let checked: Vec<_> = stream::iter(ids)
            .map(|id| async move {
                let encoded = encode_path_segment(&id);
                let owner = match self.find_owner(parts, collection, &encoded).await {
                    Destination::Upstream(owner) | Destination::Owner(owner, _) => Some(owner),
                    Destination::Routes | Destination::Answer(_) | Destination::Locks => None,
                };
                (id, owner)
            })
            .buffer_unordered(16)
            .take_until(tokio::time::sleep(longest.saturating_mul(2)))
            .collect()
            .await;
        if checked.len() < total {
            let unchecked = total.saturating_sub(checked.len());
            tracing::warn!(target: TARGET, unchecked, "Not all entity owners checked in time");
        }
        owners.extend(checked);
        owners
    }
}

/// Whether `owner`, which answered 404 to the request of `parts` for `path`,
/// lacks the entity `key`, such as `components/ecu`, and is no owner anymore.
/// A 404 below the entity, such as for an unknown data identifier, leaves it
/// the owner, as asking all upstreams again would not change the answer.
pub(super) async fn lacks_entity(owner: &Upstream, parts: &Parts, path: &str, key: &str) -> bool {
    let entity = format!("/{key}");
    if path.trim_end_matches('/') == entity {
        return true;
    }
    let Ok(uri) = entity.parse::<Uri>() else {
        return true;
    };
    owner.look_at(parts, uri).await.status() == StatusCode::NOT_FOUND
}
