//! `GET /packages` (task 12.3): the packages with their streams and subscriber counts. It
//! merges the packages `packages[]` declares with the names `streams[].packages` use and the
//! names subscribers hold, so a package that only exists as a name shows up too
//! (`declared: false`). It works while `subscribers.enabled` is off (every count is 0).

use std::collections::BTreeMap;

use axum::extract::State;
use axum::response::Response;

use crate::ApiState;
use crate::dto::{PackageInfo, PackageList};
use crate::router::ok;
use crate::subscribers::model::ALL_PACKAGES;

/// `GET /packages`.
pub(crate) async fn list(State(api): State<ApiState>) -> Response {
    let config = api.config().config();
    let mut packages: BTreeMap<String, PackageInfo> = BTreeMap::new();
    let entry = |packages: &mut BTreeMap<String, PackageInfo>, id: &str| {
        packages
            .entry(id.to_owned())
            .or_insert_with(|| PackageInfo {
                id: id.to_owned(),
                name: None,
                declared: false,
                countries: None,
                streams: Vec::new(),
                subscribers: 0,
            })
            .clone()
    };
    for p in &config.packages {
        let mut info = entry(&mut packages, &p.id);
        info.name.clone_from(&p.name);
        info.declared = true;
        info.countries = (!p.countries.is_empty()).then(|| p.countries.clone());
        packages.insert(p.id.clone(), info);
    }
    for stream in &config.streams {
        for id in &stream.packages {
            let mut info = entry(&mut packages, id);
            if !info.streams.contains(&stream.id) {
                info.streams.push(stream.id.clone());
            }
            packages.insert(id.clone(), info);
        }
    }
    let mut wildcard = 0;
    if let Some(store) = api.auth().subscriber_access().store() {
        for (name, count) in store.package_counts() {
            if name == ALL_PACKAGES {
                wildcard = count as u64;
                continue;
            }
            let mut info = entry(&mut packages, &name);
            info.subscribers = count as u64;
            packages.insert(name, info);
        }
    }
    ok(
        &api,
        &PackageList {
            packages: packages.into_values().collect(),
            wildcard_subscribers: wildcard,
        },
    )
}
