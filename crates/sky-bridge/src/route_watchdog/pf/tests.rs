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
    root: String,
    loaded: String,
    enabled: bool,
    fail: Vec<&'static str>,
    calls: RefCell<Vec<String>>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            root: DEFAULT.into(),
            loaded: format!("{V4}\n{V6}\n"),
            enabled: true,
            fail: vec![],
            calls: RefCell::default(),
        }
    }
}

impl Pf for Fake {
    fn run(&self, args: &[&str], input: Option<&str>) -> Result<String> {
        self.calls.borrow_mut().push(args.join(" "));
        if matches!(args, ["-a", _, "-nf" | "-f", "-"]) {
            assert_eq!(input, Some(rules(8443).as_str()));
            assert!(!input.unwrap().contains("rdr pass"));
        } else {
            assert!(input.is_none());
        }
        if self.fail.iter().any(|flag| args.contains(flag)) {
            bail!("simulated failure: {args:?}");
        }
        Ok(match args {
            ["-s", "nat"] => self.root.clone(),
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
        let pf = Fake { root, ..Fake::default() };
        let lease = Lease::acquire(&pf, 8443).unwrap();
        lease.release(&pf).unwrap();
        assert_eq!(
            pf.calls.borrow().join("\n"),
            format!(
                "-s nat\n-a {anchor} -nf -\n-E\n-a {anchor} -f -\n-s info\n-s nat\n\
                 -a {anchor} -s nat\n-a {anchor} -F nat\n-X 4294967298"
            )
        );
    }
}

#[test]
fn missing_or_restricted_hook_never_changes_pf() {
    for root in ["", "anchor \"com.apple/*\" all", "rdr-anchor \"com.apple/*\" on en0"] {
        let pf = Fake { root: root.into(), ..Fake::default() };
        assert!(Lease::acquire(&pf, 8443).is_err());
        assert_eq!(pf.calls.borrow().as_slice(), ["-s nat"]);
    }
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
