//! State snapshot around a change (`net_change` with `snapshot: true`): the
//! same read-only shows before and after, parsed by TextFSM, and the rows
//! that changed. A BGP peer that left Established, an interface that went
//! down, an ONT that went offline: each is one line of the diff, not two
//! screens for the model to compare. Idea from pyATS Genie `learn` + `diff`
//! and the NUTS / netlab pre/post checks (concepts only); per-field volatile
//! columns (counters, uptimes) are left out of the comparison.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use crate::textfsm::Row;

/// The default shows per vendor: neighbors, interfaces and, on an OLT, the
/// ONT state. Every one has a bundled ntc template; a vendor not listed gets
/// no default (pass `snapshot_commands`).
pub(crate) fn default_commands(vendor: &str) -> &'static [&'static str] {
    match vendor {
        "cisco_ios" | "cisco_iosxe" => &[
            "show ip interface brief",
            "show ip bgp summary",
            "show ip ospf neighbor",
        ],
        "cisco_nxos" => &[
            "show interface brief",
            "show ip bgp summary",
            "show ip ospf neighbor",
        ],
        "cisco_xr" => &[
            "show ip interface brief",
            "show ip bgp summary",
            "show ospf neighbor",
        ],
        "huawei_vrp" => &["display interface brief", "display bgp peer"],
        "huawei_olt" => &["display board 0"],
        // The ntc index rows for these end in `without-paging`.
        "mikrotik_router_os" => &[
            "/interface print terse without-paging",
            "/routing bgp peer print status without-paging",
            "/routing ospf neighbor print terse without-paging",
        ],
        "zte_olt" => &["show interface brief"],
        _ => &[],
    }
}

/// Counters, rates and clocks: they move between two reads with nothing
/// changed, so they are not compared (still shown in the rows).
fn volatile(col: &str) -> bool {
    const PARTS: &[&str] = &[
        "uptime",
        "up_down",
        "updown",
        "time",
        "age",
        "uti",
        "errors",
        "msg_",
        "messages",
        "packets",
        "bytes",
        "rate",
        "counter",
        "queue",
        "out_q",
        "in_q",
        "table_version",
        "last_",
        "dead",
        "rx",
        "tx",
        "adjacency",
    ];
    PARTS.iter().any(|p| col.contains(p))
}

/// Two numbers in a column that is not one of the few whose number is the
/// configuration (AS, MTU, VLAN, speed): a counter that moved by itself,
/// like the prefix count in `state_pfxrcd` (`1000 -> 1003`). `1000 ->
/// Idle` is still a change.
fn counter_moved(col: &str, x: &Value, y: &Value) -> bool {
    const CONFIG: &[&str] = &["as", "mtu", "vlan", "speed", "priority", "vrf"];
    let num = |v: &Value| flat(v).trim().trim_end_matches('%').parse::<f64>().is_ok();
    num(x) && num(y) && !CONFIG.iter().any(|c| col.contains(c))
}

/// The columns that name a row: the first one that is not volatile, plus
/// any second identifying column (port + ONT id on an OLT, VRF + peer).
fn key_of(cols: &[String], row: &Row) -> String {
    // Exact names: a suffix match took `ip_address` into the key, and an
    // interface whose IP changed showed as gone + new instead of one change.
    const NAMES: &[&str] = &[
        "interface",
        "intf",
        "port",
        "peer",
        "neighbor",
        "bgp_neighbor",
        "bgp_neigh",
        "neighbor_id",
        "router_id",
        "ont_id",
        "slot",
        "slot_id",
        "name",
        "vrf",
        "address_family",
    ];
    let mut key: Vec<String> = cols
        .iter()
        .filter(|c| NAMES.contains(&c.as_str()))
        .filter_map(|c| row.get(c).map(|v| format!("{c}={}", flat(v))))
        .collect();
    if key.is_empty() {
        key = cols
            .iter()
            .find(|c| !volatile(c))
            .and_then(|c| row.get(c).map(|v| format!("{c}={}", flat(v))))
            .into_iter()
            .collect();
    }
    key.join(" ")
}

fn flat(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// What changed in one table: rows gone, rows new, and for a row present in
/// both the non-volatile fields that differ (`state: Established -> Idle`).
pub(crate) fn diff_table(cols: &[String], before: &[Row], after: &[Row]) -> Vec<String> {
    // Two rows with the same key (a table the key columns do not tell
    // apart) stay two rows: the second gets `#2`, in order.
    let index = |rows: &[Row]| -> BTreeMap<String, Row> {
        let mut m = BTreeMap::new();
        for r in rows {
            let k = key_of(cols, r);
            let mut kk = k.clone();
            let mut n = 1;
            while m.contains_key(&kk) {
                n += 1;
                kk = format!("{k} #{n}");
            }
            m.insert(kk, r.clone());
        }
        m
    };
    let (b, a) = (index(before), index(after));
    let mut out = Vec::new();
    for (k, row) in &b {
        match a.get(k) {
            None => out.push(format!("- gone: {k}")),
            Some(now) => {
                let changed: Vec<String> = cols
                    .iter()
                    .filter(|c| !volatile(c))
                    .filter_map(|c| {
                        let (x, y) = (row.get(c)?, now.get(c)?);
                        (x != y && !counter_moved(c, x, y))
                            .then(|| format!("{c}: {} -> {}", flat(x), flat(y)))
                    })
                    .collect();
                if !changed.is_empty() {
                    out.push(format!("~ {k}: {}", changed.join(", ")));
                }
            }
        }
    }
    for k in a.keys().filter(|k| !b.contains_key(*k)) {
        out.push(format!("+ new: {k}"));
    }
    out
}

/// One parsed show of a snapshot: the template's columns and rows, or why
/// it could not be compared (kept as the raw text's note).
pub(crate) type Table = Result<(Vec<String>, Vec<Row>), String>;

/// Parses each `(command, output)` of a snapshot run.
pub(crate) fn take(vendor: &str, outputs: &[(String, String)]) -> Vec<(String, Table)> {
    outputs
        .iter()
        .map(|(cmd, out)| {
            let t = crate::textfsm::parse(vendor, cmd, out).map(|(_, cols, rows)| (cols, rows));
            (cmd.clone(), t)
        })
        .collect()
}

/// The diff of two snapshots of the same commands, as JSON for the
/// `net_change` result: per command the changed rows, or why it was not
/// compared. `changed` is true when any table lost, gained or changed a row.
pub(crate) fn compare(before: &[(String, Table)], after: &[(String, Table)]) -> Value {
    let mut per = Map::new();
    let mut changed = false;
    for ((cmd, b), (_, a)) in before.iter().zip(after) {
        let v = match (b, a) {
            (Ok((cols, rb)), Ok((_, ra))) => {
                let d = diff_table(cols, rb, ra);
                changed |= !d.is_empty();
                json!({"rows_before": rb.len(), "rows_after": ra.len(), "changes": d})
            }
            (Err(e), _) | (_, Err(e)) => json!({"not_compared": e}),
        };
        per.insert(cmd.clone(), v);
    }
    json!({"changed": changed, "tables": per})
}

/// The lines of a [`compare`] result that lost something: a row gone or a
/// field changed, prefixed by their command. A new row alone is not a loss:
/// adding a VLAN or a peer is often the point of the change.
pub(crate) fn losses(diff: &Value) -> Vec<String> {
    let Some(tables) = diff["tables"].as_object() else {
        return Vec::new();
    };
    tables
        .iter()
        .flat_map(|(cmd, t)| {
            t["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|l| l.starts_with("- ") || l.starts_with("~ "))
                .map(move |l| format!("`{cmd}` {l}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pairs: &[(&str, &str)]) -> Row {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), Value::String(v.to_string())))
            .collect()
    }

    #[test]
    fn a_peer_that_left_established_shows_and_counters_do_not() {
        let cols: Vec<String> = ["peer", "asn", "msg_rcvd", "up_down", "state"]
            .map(String::from)
            .into();
        let before = [
            row(&[
                ("peer", "10.0.0.1"),
                ("asn", "65001"),
                ("msg_rcvd", "100"),
                ("up_down", "1d"),
                ("state", "Established"),
            ]),
            row(&[
                ("peer", "10.0.0.2"),
                ("asn", "65002"),
                ("msg_rcvd", "5"),
                ("up_down", "2d"),
                ("state", "Established"),
            ]),
            row(&[
                ("peer", "10.0.0.3"),
                ("asn", "65003"),
                ("msg_rcvd", "9"),
                ("up_down", "3d"),
                ("state", "Established"),
            ]),
        ];
        let after = [
            // Counters and uptime moved, nothing else: no line.
            row(&[
                ("peer", "10.0.0.1"),
                ("asn", "65001"),
                ("msg_rcvd", "180"),
                ("up_down", "1d1h"),
                ("state", "Established"),
            ]),
            row(&[
                ("peer", "10.0.0.2"),
                ("asn", "65002"),
                ("msg_rcvd", "5"),
                ("up_down", "00:00:03"),
                ("state", "Idle"),
            ]),
            row(&[
                ("peer", "10.0.0.9"),
                ("asn", "65009"),
                ("msg_rcvd", "1"),
                ("up_down", "1m"),
                ("state", "Connect"),
            ]),
        ];
        assert_eq!(
            diff_table(&cols, &before, &after),
            [
                "~ peer=10.0.0.2: state: Established -> Idle",
                "- gone: peer=10.0.0.3",
                "+ new: peer=10.0.0.9",
            ]
        );
        assert!(diff_table(&cols, &before, &before).is_empty());
    }

    #[test]
    fn prefix_counts_move_freely_but_a_peer_going_down_does_not() {
        // NX-OS / XR summary: the peer is `bgp_neigh`, the router id repeats.
        let cols: Vec<String> = ["router_id", "bgp_neigh", "neigh_as", "state_pfxrcd"]
            .map(String::from)
            .into();
        let r = |n: &str, as_: &str, st: &str| {
            row(&[
                ("router_id", "1.1.1.1"),
                ("bgp_neigh", n),
                ("neigh_as", as_),
                ("state_pfxrcd", st),
            ])
        };
        let b = [r("10.0.0.1", "65001", "1000"), r("10.0.0.2", "65002", "50")];
        let a = [
            r("10.0.0.1", "65001", "1003"),
            r("10.0.0.2", "65002", "Idle"),
        ];
        assert_eq!(
            diff_table(&cols, &b, &a),
            ["~ router_id=1.1.1.1 bgp_neigh=10.0.0.2: state_pfxrcd: 50 -> Idle"]
        );
        // An AS number is configuration, not a counter.
        let a = [r("10.0.0.1", "65009", "1000"), r("10.0.0.2", "65002", "50")];
        assert_eq!(diff_table(&cols, &b, &a).len(), 1);
        // Rows the key cannot tell apart stay apart.
        let same = [row(&[("x", "1")]), row(&[("x", "1")])];
        let one = [row(&[("x", "1")])];
        let xcol = vec!["x".to_string()];
        assert_eq!(diff_table(&xcol, &same, &one), ["- gone: x=1 #2"]);
    }

    #[test]
    fn an_offline_ont_is_keyed_by_port_and_id() {
        let cols: Vec<String> = ["port", "ont_id", "run_state", "last_uptime"]
            .map(String::from)
            .into();
        let b = [
            row(&[
                ("port", "0/1/0"),
                ("ont_id", "1"),
                ("run_state", "online"),
                ("last_uptime", "x"),
            ]),
            row(&[
                ("port", "0/1/0"),
                ("ont_id", "2"),
                ("run_state", "online"),
                ("last_uptime", "x"),
            ]),
        ];
        let a = [
            row(&[
                ("port", "0/1/0"),
                ("ont_id", "1"),
                ("run_state", "online"),
                ("last_uptime", "y"),
            ]),
            row(&[
                ("port", "0/1/0"),
                ("ont_id", "2"),
                ("run_state", "offline"),
                ("last_uptime", "x"),
            ]),
        ];
        assert_eq!(
            diff_table(&cols, &b, &a),
            ["~ port=0/1/0 ont_id=2: run_state: online -> offline"]
        );
    }

    #[test]
    fn compare_reports_tables_it_could_not_parse() {
        let cols = vec!["interface".to_string(), "status".to_string()];
        let up = vec![row(&[("interface", "Gi0/0"), ("status", "up")])];
        let down = vec![row(&[("interface", "Gi0/0"), ("status", "down")])];
        let before = vec![
            (
                "show ip interface brief".to_string(),
                Ok((cols.clone(), up)),
            ),
            (
                "show odd".to_string(),
                Err("no TextFSM template".to_string()),
            ),
        ];
        let after = vec![
            ("show ip interface brief".to_string(), Ok((cols, down))),
            (
                "show odd".to_string(),
                Err("no TextFSM template".to_string()),
            ),
        ];
        let v = compare(&before, &after);
        assert_eq!(v["changed"], true);
        assert_eq!(
            v["tables"]["show ip interface brief"]["changes"][0],
            "~ interface=Gi0/0: status: up -> down"
        );
        assert!(v["tables"]["show odd"]["not_compared"].is_string());
        assert_eq!(
            losses(&v),
            ["`show ip interface brief` ~ interface=Gi0/0: status: up -> down"]
        );
        let only_new = json!({"tables": {"x": {"changes": ["+ new: peer=1"]}}});
        assert!(losses(&only_new).is_empty());
        // Every default show has a bundled template.
        for vendor in [
            "cisco_ios",
            "cisco_nxos",
            "cisco_xr",
            "huawei_vrp",
            "huawei_olt",
            "mikrotik_router_os",
            "zte_olt",
        ] {
            for cmd in default_commands(vendor) {
                let err = crate::textfsm::parse(vendor, cmd, "").unwrap_err();
                assert!(
                    !err.starts_with("no TextFSM template"),
                    "{vendor} `{cmd}`: {err}"
                );
            }
        }
    }
}
