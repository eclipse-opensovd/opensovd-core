// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! Which upstream owns an entity the server does not hold.

use std::collections::HashMap;
use std::sync::{PoisonError, RwLockReadGuard, RwLockWriteGuard};

use futures::future::join_all;
use http::request::Parts;
use http::{StatusCode, Uri};

use super::{Destination, Federation, Upstream};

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
    /// A single upstream takes it without asking. Of several, entities come
    /// and go at runtime, and only a look tells whose it is, one that is safe
    /// for any request. The first upstream in order that has the entity owns
    /// it, so a later one only does if every one before it answered that it
    /// lacks the entity, whatever the client's token: an id has to name the
    /// same entity for every client. An upstream before it that does not let
    /// the client look may have the entity, and answers for itself; one that
    /// failed, or did not answer in time, may have it as well, so its failure
    /// is the answer. The owner is remembered for all clients.
    pub(super) async fn find_owner(
        &self,
        parts: &Parts,
        collection: &str,
        id: &str,
    ) -> Destination {
        let candidates: Vec<_> = self.entity_upstreams().cloned().collect();
        if let [only] = candidates.as_slice() {
            return Destination::Upstream(only.clone());
        }
        let key = format!("{collection}/{id}");
        if let Some(owner) = self.owners().get(&key).cloned() {
            return Destination::Owner(owner, key);
        }
        let Ok(uri) = format!("/{key}").parse::<Uri>() else {
            return Destination::Routes;
        };
        let looks = candidates.iter().map(|c| c.look_at(parts, uri.clone()));
        let answers = join_all(looks).await;

        for (upstream, answer) in candidates.into_iter().zip(answers) {
            let status = answer.status();
            if status.is_success() {
                self.owners_mut().insert(key, upstream.clone());
                return Destination::Upstream(upstream);
            }
            if status.is_server_error() {
                return Destination::Answer(answer);
            }
            if status != StatusCode::NOT_FOUND {
                return Destination::Upstream(upstream);
            }
        }
        Destination::Routes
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
