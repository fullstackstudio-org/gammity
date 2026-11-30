//! `GET /packages`: the packages with their streams. It merges the packages `packages[]`
//! declares with the names `streams[].packages` use, so a package that only exists as a name
//! shows up too (`declared: false`).

use std::collections::BTreeMap;

use axum::extract::State;
use axum::response::Response;

use crate::ApiState;
use crate::dto::{PackageInfo, PackageList};
use crate::router::ok;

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
    ok(
        &api,
        &PackageList {
            packages: packages.into_values().collect(),
        },
    )
}
