// SPDX-License-Identifier: MPL-2.0
//! Finds a server by its domain alone: an SRV record (RFC 2782) `_manpack._udp.example.com` says on which machine and
//! port it runs. A false answer gains an attacker nothing, since the server's fingerprint is remembered by the name the
//! user entered.

use std::hash::{BuildHasher, Hasher, RandomState};

/// Where to try, in the order given by the priorities, and at random by weight among equals.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    priority: u16,
    weight: u16,
    host: String,
    port: u16,
}

/// Names in DNS are shorter.
#[cfg(windows)]
const MAX_NAME: usize = 256;
/// More than this is no server list but an attack.
const MAX_RECORDS: usize = 16;

/// Host and port of each server for that domain; empty if there is no such record.
pub async fn servers(domain: &str) -> Vec<(String, u16)> {
    let name = format!("_manpack._udp.{domain}");
    let records = query(name).await;
    in_order(records, |below| {
        // Only spreads the load, so it need not be a secret
        let random = RandomState::new().build_hasher().finish();
        (random % u64::from(below)) as u32
    })
}

fn in_order(mut records: Vec<Record>, mut random: impl FnMut(u32) -> u32) -> Vec<(String, u16)> {
    records.truncate(MAX_RECORDS);
    // "." means that there is deliberately none
    records.retain(|r| !r.host.is_empty() && r.host != "." && r.port != 0);
    // Those without weight first, as the RFC wants it, so that they have a small chance as well
    records.sort_by_key(|r| (r.priority, r.weight));
    let mut ordered = Vec::with_capacity(records.len());
    while let Some(first) = records.first() {
        let equals = records.iter().take_while(|r| r.priority == first.priority);
        let weights: Vec<u32> = equals.map(|r| r.weight.into()).collect();
        let mut left = random(weights.iter().sum::<u32>() + 1);
        let chosen = weights.iter().position(|w| {
            let hit = left <= *w;
            left = left.saturating_sub(*w);
            hit
        });
        let record = records.remove(chosen.unwrap_or(0));
        ordered.push((record.host.trim_end_matches('.').to_owned(), record.port));
    }
    ordered
}

#[cfg(windows)]
async fn query(name: String) -> Vec<Record> {
    tokio::task::spawn_blocking(move || ask_windows(&name)).await.unwrap_or_default()
}

#[cfg(windows)]
fn ask_windows(name: &str) -> Vec<Record> {
    use windows_sys::Win32::NetworkManagement::Dns::{
        DNS_QUERY_STANDARD, DNS_RECORDW, DNS_TYPE_SRV, DnsFree, DnsFreeRecordList, DnsQuery_W,
    };
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut list = std::ptr::null_mut();
    // SAFETY: the name is terminated and outlives the call; the rest may be null
    let result = unsafe {
        DnsQuery_W(
            wide.as_ptr(),
            DNS_TYPE_SRV,
            DNS_QUERY_STANDARD,
            std::ptr::null_mut(),
            &raw mut list,
            std::ptr::null_mut(),
        )
    };
    if result != 0 {
        return Vec::new();
    }
    let mut records = Vec::new();
    let mut next = list.cast::<DNS_RECORDW>().cast_const();
    // SAFETY: Windows gives a list of valid records that ends with null, and we free it only below
    while let Some(record) = unsafe { next.as_ref() } {
        next = record.pNext;
        // The answer can bring the addresses of the machines along
        if record.wType != DNS_TYPE_SRV {
            continue;
        }
        // SAFETY: for this type, this is the member in use
        let srv = unsafe { record.Data.Srv };
        records.push(Record {
            priority: srv.wPriority,
            weight: srv.wWeight,
            // SAFETY: a terminated string within the list
            host: unsafe { text(srv.pNameTarget) },
            port: srv.wPort,
        });
    }
    // SAFETY: from the call above, and not used any more
    unsafe { DnsFree(list.cast_const().cast(), DnsFreeRecordList) };
    records
}

/// # Safety
/// `text` must be null or point to a terminated string.
#[cfg(windows)]
unsafe fn text(text: *const u16) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: up to the end that the caller promises
    let length = (0..MAX_NAME).take_while(|n| unsafe { *text.add(*n) } != 0).count();
    // SAFETY: as above
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) })
}

#[cfg(not(windows))]
async fn query(name: String) -> Vec<Record> {
    use hickory_resolver::proto::rr::RData;
    use hickory_resolver::{ResolverBuilder, TokioResolver};
    // With the servers that this PC is set up to ask
    let Ok(resolver) = TokioResolver::builder_tokio().and_then(ResolverBuilder::build) else { return Vec::new() };
    // The final dot keeps the PC's own domain from being added
    let Ok(answer) = resolver.srv_lookup(format!("{name}.")).await else { return Vec::new() };
    let records = answer.answers().iter().filter_map(|r| if let RData::SRV(srv) = &r.data { Some(srv) } else { None });
    records
        .map(|srv| Record {
            priority: srv.priority,
            weight: srv.weight,
            host: srv.target.to_ascii().trim_end_matches('.').to_owned(),
            port: srv.port,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(priority: u16, weight: u16, host: &str) -> Record {
        Record { priority, weight, host: host.into(), port: 5 }
    }

    #[test]
    fn the_best_priority_comes_first_and_weight_decides_among_equals() {
        let records =
            [record(20, 0, "backup."), record(10, 90, "big."), record(10, 10, "small."), record(5, 0, ".")].to_vec();
        let hosts = |n| in_order(records.clone(), |below| n % below).into_iter().map(|(h, _)| h).collect::<Vec<_>>();
        assert_eq!(hosts(0), ["small", "big", "backup"]);
        assert_eq!(hosts(100), ["big", "small", "backup"]);
        let first = (0..=100).filter(|n| hosts(*n)[0] == "big").count();
        assert_eq!(first, 90);
        assert_eq!(in_order(Vec::new(), |_| 0).len(), 0);
        assert_eq!(in_order(vec![record(1, 0, "a"); 1000], |_| 0).len(), MAX_RECORDS);
    }

    /// Asks the internet, so it runs only by hand: `cargo test -p manpack-core dns -- --ignored`
    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn a_real_record() {
        let found = query("_imaps._tcp.gmail.com".into()).await;
        assert!(found.iter().any(|r| r.host == "imap.gmail.com" && r.port == 993), "{found:?}");
        assert_eq!(query("_manpack._udp.example.com".into()).await.len(), 0);
    }
}
