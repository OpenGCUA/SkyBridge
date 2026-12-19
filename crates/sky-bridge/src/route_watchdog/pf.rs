//! Never replace filter, scrub, or main rulesets. The system's wildcard calls
//! direct child anchors, and older installations may already have a dedicated
//! rdr hook. When the live NAT table lacks a compatible rdr-anchor, only
//! translation rules (`pfctl -N`) are restored or extended verbatim.
use super::PF_ANCHOR;
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::io::Write;
use std::process::{Command, Stdio};
use tracing::warn;

const CHILD: &str = "com.apple/com.skybridge.local";
const PF_CONF: &str = "/etc/pf.conf";

#[cfg(test)]
mod tests;

pub(super) trait Pf {
    fn run(&self, args: &[&str], input: Option<&str>) -> Result<String>;
}

pub(super) struct Pfctl;

impl Pf for Pfctl {
    fn run(&self, args: &[&str], input: Option<&str>) -> Result<String> {
        let mut child = Command::new("/sbin/pfctl")
            .args(args)
            .env("LC_ALL", "C")
            .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("cannot launch pfctl")?;
        let write = child.stdin.take().zip(input)
            .map(|(mut pipe, text)| pipe.write_all(text.as_bytes()));
        let out = child.wait_with_output().context("cannot wait for pfctl")?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !out.status.success() {
            let reason = stderr.lines().rev().find(|s| !s.trim().is_empty()).unwrap_or("no details");
            bail!("pfctl {}: {}", out.status, reason);
        }
        write.transpose().context("cannot write PF rules")?;
        let mut stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        // macOS prints the reference for -E to stderr on some releases.
        if args == ["-E"] {
            stdout.push('\n');
            stdout.push_str(&stderr);
        }
        Ok(stdout)
    }
}

fn hook(table: &str) -> Result<&'static str> {
    let has = |name: &str| table.lines().any(|line| {
        let mut fields = line.split_whitespace();
        fields.next() == Some("rdr-anchor")
            && fields.next().map(|s| s.trim_matches('"')) == Some(name)
            && matches!(fields.next(), None | Some("all"))
    });
    if has(PF_ANCHOR) {
        Ok(PF_ANCHOR)
    } else if has("com.apple/*") || has(CHILD) {
        Ok(CHILD)
    } else {
        bail!("PF has no compatible rdr-anchor; system rules were left unchanged")
    }
}

fn ensure_hook(pf: &impl Pf) -> Result<&'static str> {
    let mut nat = pf.run(&["-s", "nat"], None)?;
    if let Ok(anchor) = hook(&nat) {
        return Ok(anchor);
    }

    // Fresh macOS boots or daemons that flushed NAT may have an empty translation table
    // even though /etc/pf.conf defines `rdr-anchor "com.apple/*"`. `-N` loads translation
    // rules only and leaves filter/scrub/option rules untouched.
    if nat.trim().is_empty() {
        match pf.run(&["-N", "-f", PF_CONF], None) {
            Ok(_) => {
                nat = pf.run(&["-s", "nat"], None)?;
                if let Ok(anchor) = hook(&nat) {
                    return Ok(anchor);
                }
            }
            Err(err) => {
                warn!(%err, "failed loading PF translation rules from {PF_CONF}; falling back to dedicated rdr-anchor");
            }
        }
    }

    // Preserve every existing non-empty NAT/RDR rule verbatim and append our dedicated anchor.
    let mut combined = String::new();
    for line in nat.lines() {
        if !line.trim().is_empty() {
            combined.push_str(line);
            combined.push('\n');
        }
    }
    combined.push_str(&format!("rdr-anchor \"{PF_ANCHOR}\"\n"));

    pf.run(&["-N", "-nf", "-"], Some(&combined))
        .context("PF translation rules dry-run failed; system rules were left unchanged")?;
    pf.run(&["-N", "-f", "-"], Some(&combined))
        .context("failed installing SkyBridge rdr-anchor into PF translation table")?;

    let nat_after = pf.run(&["-s", "nat"], None)?;
    hook(&nat_after).map_err(|err| {
        let observed: Vec<&str> = nat_after
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        warn!(?observed, "PF NAT table still lacks compatible rdr-anchor after -N -f");
        anyhow!("{err} (observed NAT lines: {})", observed.join("; "))
    })
}

fn rules(port: u16) -> String {
    // No 'pass' shortcut: retain the system's own filtering policy.
    format!(
        "rdr on lo0 inet proto tcp from 127.0.0.1 to 127.0.0.1 port 443 -> 127.0.0.1 port {port}\n\
         rdr on lo0 inet6 proto tcp from ::1 to ::1 port 443 -> ::1 port {port}\n"
    )
}

fn verify_rules(table: &str, port: u16) -> Result<()> {
    for addr in ["127.0.0.1", "::1"] {
        let expected = format!(" to {addr} port 443 -> {addr} port {port}");
        ensure!(table.lines().any(|s| {
            let s = s.replace("port = ", "port ").replace("port https ", "port 443 ");
            s.starts_with("rdr on lo0 ") && s.contains("proto tcp ")
                && s.trim_end().ends_with(&expected)
        }), "PF did not load the loopback redirect for {addr} to port {port}");
    }
    Ok(())
}

#[derive(Debug)]
pub(super) struct Lease {
    anchor: &'static str,
    reference: u64,
}

impl Lease {
    pub(super) fn acquire(pf: &impl Pf, port: u16) -> Result<Self> {
        ensure!(port != 0 && port != 443, "invalid local split port");
        let anchor = ensure_hook(pf)?;
        let text = rules(port);
        pf.run(&["-a", anchor, "-nf", "-"], Some(&text))?;
        let response = pf.run(&["-E"], None)?;
        let reference = response.lines().find_map(|s| {
            let (label, value) = s.split_once(':')?;
            if label.trim() != "Token" { return None; }
            value.trim().parse::<u64>().ok()
        }).context("pfctl -E did not return a PF reference")?;
        let lease = Self { anchor, reference };
        if let Err(e) = lease.load(pf, port, &text) {
            if let Err(cleanup) = lease.release(pf) {
                bail!("{e}; PF cleanup failed: {cleanup}");
            }
            return Err(e);
        }
        Ok(lease)
    }

    fn load(&self, pf: &impl Pf, port: u16, text: &str) -> Result<()> {
        pf.run(&["-a", self.anchor, "-f", "-"], Some(text))?;
        let info = pf.run(&["-s", "info"], None)?;
        ensure!(info.lines().any(|s| s.split_whitespace().take(2).eq(["Status:", "Enabled"])),
            "PF is disabled");
        ensure!(hook(&pf.run(&["-s", "nat"], None)?)? == self.anchor,
            "PF rdr-anchor changed during setup");
        verify_rules(&pf.run(&["-a", self.anchor, "-s", "nat"], None)?, port)
    }

    pub(super) fn release(self, pf: &impl Pf) -> Result<()> {
        let flush = pf.run(&["-a", self.anchor, "-F", "nat"], None);
        // Always balance our own -E, even if flushing the child failed.
        pf.run(&["-X", &self.reference.to_string()], None)?;
        flush.map(|_| ())
    }
}

pub(super) fn clean_stale(pf: &impl Pf) -> Result<()> {
    // Recovery after an unclean shutdown or upgrade. Do not flush other anchors.
    for name in [PF_ANCHOR, CHILD, super::LEGACY_PF_ANCHOR] {
        if !pf.run(&["-a", name, "-s", "nat"], None)?.trim().is_empty() {
            pf.run(&["-a", name, "-F", "nat"], None)?;
        }
    }
    Ok(())
}
