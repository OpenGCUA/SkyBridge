use super::*;
use std::cell::RefCell;

const DEFAULT: &str = "nat-anchor \"com.apple/*\" all\nrdr-anchor \"com.apple/*\" all\n";
const V4: &str = "rdr on lo0 inet proto tcp from 127.0.0.1 to 127.0.0.1 port = 443 -> 127.0.0.1 port 8443";
const V6: &str = "rdr on lo0 inet6 proto tcp from ::1 to ::1 port = https -> ::1 port 8443";

#[cfg(target_os = "macos")]
#[test]
fn macos_parser_accepts_redirects_without_main_rules() {
    // -n parses only. No root or access to the live ruleset needed.
    let parsed = Pfctl.run(&["-a", CHILD, "-nvf", "-"], Some(&rules(8443))).unwrap();
    verify_rules(&parsed, 8443).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn macos_parser_accepts_preserved_nat_plus_dedicated_anchor() {
    let combined = format!(
        "nat-anchor \"com.corp.vpn/*\" all\n\
         rdr on utun3 inet proto tcp from any to any port = 443 -> 127.0.0.1 port 9443\n\
         rdr-anchor \"{PF_ANCHOR}\"\n"
    );
    let parsed = Pfctl.run(&["-N", "-nvf", "-"], Some(&combined)).unwrap();
    assert!(parsed.contains(&format!("rdr-anchor \"{PF_ANCHOR}\"")));
}

#[test]
fn errors_leave_hosts_intact_and_drop_pf_reference() {
    let path = std::env::temp_dir().join(format!("skybridge-hosts-{}", uuid::Uuid::new_v4()));
    let applier = super::super::MacOsRouteApplier {
        hosts_path: path.clone(),
        ..Default::default()
    };
    let orig = "127.0.0.1 localhost\n";
    std::fs::write(&path, orig).unwrap();
    let bad = Fake { enabled: false, ..Default::default() };
    assert!(applier.activate_with(&bad, 8443).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), orig);
    std::fs::remove_file(&path).unwrap();
    let good = Fake::default();
    assert!(applier.activate_with(&good, 8443).is_err());
    assert!(!path.exists());
    assert!(good.calls.borrow().last().unwrap().starts_with("-X "));
}

struct Fake {
    root: RefCell<String>,
    pf_conf_nat: Option<String>,
    loaded: String,
    enabled: bool,
    fail: Vec<&'static str>,
    calls: RefCell<Vec<String>>,
    nat_inputs: RefCell<Vec<String>>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            root: RefCell::new(DEFAULT.into()),
            pf_conf_nat: Some(DEFAULT.into()),
            loaded: format!("{V4}\n{V6}\n"),
            enabled: true,
            fail: vec![],
            calls: RefCell::default(),
            nat_inputs: RefCell::default(),
        }
    }
}

impl Pf for Fake {
    fn run(&self, args: &[&str], input: Option<&str>) -> Result<String> {
        self.calls.borrow_mut().push(args.join(" "));
        if matches!(args, ["-a", _, "-nf" | "-f", "-"]) {
            assert_eq!(input, Some(rules(8443).as_str()));
            assert!(!input.unwrap().contains("rdr pass"));
        } else if matches!(args, ["-N", "-nf" | "-f", "-"]) {
            let text = input.expect("pfctl -N -nf/-f - requires stdin");
            self.nat_inputs.borrow_mut().push(text.to_owned());
        } else {
            assert!(input.is_none());
        }
        if self.fail.iter().any(|flag| args.contains(flag)) {
            bail!("simulated failure: {args:?}");
        }
        Ok(match args {
            ["-s", "nat"] => self.root.borrow().clone(),
            ["-N", "-f", PF_CONF] => {
                let Some(ref loaded) = self.pf_conf_nat else {
                    bail!("simulated missing {PF_CONF}");
                };
                *self.root.borrow_mut() = loaded.clone();
                String::new()
            }
            ["-N", "-nf", "-"] => String::new(),
            ["-N", "-f", "-"] => {
                // Simulate pfctl printing `all` on loaded rdr-anchor lines when read back via `-s nat`.
                let normalized = input
                    .unwrap()
                    .lines()
                    .map(|line| {
                        if line == format!("rdr-anchor \"{PF_ANCHOR}\"") {
                            format!("rdr-anchor \"{PF_ANCHOR}\" all")
                        } else {
                            line.to_owned()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n";
                *self.root.borrow_mut() = normalized;
                String::new()
            }
            ["-E"] => "pf enabled\nToken : 4294967298\n".into(),
            ["-s", "info"] if self.enabled => "Status: Enabled for 0 days".into(),
            ["-s", "info"] => "Status: Disabled".into(),
            ["-a", _, "-s", "nat"] => self.loaded.clone(),
            ["-a", _, "-nf" | "-f", "-"] | ["-a", _, "-F", "nat"] | ["-X", "4294967298"] => String::new(),
            _ => panic!("unexpected or global operation: {args:?}"),
        })
    }
}

#[test]
fn dedicated_hook_wins_over_wildcard_and_only_owned_rules_are_touched() {
    let both = format!("{DEFAULT}rdr-anchor \"{PF_ANCHOR}\" all\n");
    for (root, anchor) in [(DEFAULT.to_owned(), CHILD), (both, PF_ANCHOR)] {
        let pf = Fake { root: RefCell::new(root), ..Fake::default() };
        let lease = Lease::acquire(&pf, 8443).unwrap();
        lease.release(&pf).unwrap();
        assert_eq!(
            pf.calls.borrow().join("\n"),
            format!(
                "-s nat\n-a {anchor} -nf -\n-E\n-a {anchor} -f -\n-s info\n-s nat\n\
                 -a {anchor} -s nat\n-a {anchor} -F nat\n-X 4294967298"
            )
        );
        assert!(pf.nat_inputs.borrow().is_empty());
    }
}

#[test]
fn empty_nat_loads_pf_conf_translation_rules_and_acquires_child_anchor() {
    let pf = Fake {
        root: RefCell::new(String::new()),
        pf_conf_nat: Some(DEFAULT.into()),
        ..Fake::default()
    };
    let lease = Lease::acquire(&pf, 8443).unwrap();
    lease.release(&pf).unwrap();
    assert_eq!(
        pf.calls.borrow().join("\n"),
        format!(
            "-s nat\n-N -f {PF_CONF}\n-s nat\n-a {CHILD} -nf -\n-E\n-a {CHILD} -f -\n\
             -s info\n-s nat\n-a {CHILD} -s nat\n-a {CHILD} -F nat\n-X 4294967298"
        )
    );
    assert!(pf.nat_inputs.borrow().is_empty());
}

#[test]
fn non_empty_vpn_nat_preserves_existing_rules_verbatim_and_appends_anchor() {
    let vpn_nat = "nat-anchor \"com.corp.vpn/*\" all\n\
                   rdr on utun3 inet proto tcp from any to any port = 443 -> 127.0.0.1 port 9443\n\
                   rdr-anchor \"com.apple/*\" on en0\n";
    let pf = Fake {
        root: RefCell::new(vpn_nat.into()),
        ..Fake::default()
    };
    let lease = Lease::acquire(&pf, 8443).unwrap();
    lease.release(&pf).unwrap();

    let expected_combined = format!("{vpn_nat}rdr-anchor \"{PF_ANCHOR}\"\n");
    assert_eq!(
        pf.nat_inputs.borrow().as_slice(),
        [expected_combined.as_str(), expected_combined.as_str()]
    );
    assert_eq!(
        pf.calls.borrow().join("\n"),
        format!(
            "-s nat\n-N -nf -\n-N -f -\n-s nat\n-a {PF_ANCHOR} -nf -\n-E\n-a {PF_ANCHOR} -f -\n\
             -s info\n-s nat\n-a {PF_ANCHOR} -s nat\n-a {PF_ANCHOR} -F nat\n-X 4294967298"
        )
    );
}

#[test]
fn empty_nat_falls_back_to_dedicated_anchor_when_pf_conf_fails_or_lacks_hook() {
    // 1. /etc/pf.conf fails to load -> appends dedicated rdr-anchor via -N -nf/-f -
    let pf_missing = Fake {
        root: RefCell::new(String::new()),
        pf_conf_nat: None,
        ..Fake::default()
    };
    let lease = Lease::acquire(&pf_missing, 8443).unwrap();
    lease.release(&pf_missing).unwrap();
    let only_anchor = format!("rdr-anchor \"{PF_ANCHOR}\"\n");
    assert_eq!(
        pf_missing.nat_inputs.borrow().as_slice(),
        [only_anchor.as_str(), only_anchor.as_str()]
    );
    assert!(pf_missing.calls.borrow().iter().any(|c| c == &format!("-N -f {PF_CONF}")));

    // 2. /etc/pf.conf loads a custom NAT table without com.apple/* -> preserves it + appends anchor
    let custom_pf_conf = "nat-anchor \"com.custom/*\" all\n";
    let pf_custom = Fake {
        root: RefCell::new(String::new()),
        pf_conf_nat: Some(custom_pf_conf.into()),
        ..Fake::default()
    };
    let lease = Lease::acquire(&pf_custom, 8443).unwrap();
    lease.release(&pf_custom).unwrap();
    let expected = format!("{custom_pf_conf}rdr-anchor \"{PF_ANCHOR}\"\n");
    assert_eq!(
        pf_custom.nat_inputs.borrow().as_slice(),
        [expected.as_str(), expected.as_str()]
    );
}

#[test]
fn hook_rejects_missing_or_restricted_anchors_and_dry_run_failure_never_applies() {
    for root in ["", "anchor \"com.apple/*\" all", "rdr-anchor \"com.apple/*\" on en0"] {
        assert!(hook(root).is_err());
    }
    let pf = Fake {
        root: RefCell::new("nat-anchor \"com.corp.vpn/*\" all\n".into()),
        fail: vec!["-nf"],
        ..Fake::default()
    };
    assert!(Lease::acquire(&pf, 8443).is_err());
    assert_eq!(pf.calls.borrow().as_slice(), ["-s nat", "-N -nf -"]);
}

#[test]
fn parse_failure_does_not_enable_or_load() {
    let pf = Fake { fail: vec!["-nf"], ..Fake::default() };
    assert!(Lease::acquire(&pf, 8443).is_err());
    assert_eq!(pf.calls.borrow().join("\n"), format!("-s nat\n-a {CHILD} -nf -"));
}

#[test]
fn partial_load_disabled_pf_or_failure_undoes_only_this_lease() {
    for pf in [
        Fake { fail: vec!["-f"], ..Fake::default() },
        Fake { fail: vec!["-f", "-F"], ..Fake::default() },
        Fake { enabled: false, ..Fake::default() },
        Fake { loaded: V4.into(), ..Fake::default() },
        Fake { loaded: V6.into(), ..Fake::default() },
        Fake { loaded: format!("{V4}\n{V6}0"), ..Fake::default() },
    ] {
        assert!(Lease::acquire(&pf, 8443).is_err());
        let calls = pf.calls.borrow();
        assert!(calls.join("\n").ends_with(&format!("-a {CHILD} -F nat\n-X 4294967298")));
        assert_eq!(calls.iter().filter(|s| s.starts_with("-X ")).count(), 1);
    }
}
