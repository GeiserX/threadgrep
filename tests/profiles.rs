//! Named profiles: which one counts, that `serve` never uses one, and that none is sent to
//! another computer.

mod common;

use common::Home;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

#[test]
fn serve_refuses_config_with_serve_inside_profile_without_quoting_secret() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["harbour plan"]);
    // Secret name in broken profile with [serve] key.
    home.config("[profiles.topsecret_codename.serve]\narchive = true\n");
    let ask = json!({"version": 1, "search": {"queries": ["harbour"]}}).to_string();
    let (v, code) = home.serve(&[], ask.as_bytes());
    assert_eq!(code, 2, "{v:#}");
    assert_eq!(v["error"]["code"], "broken");
    assert!(!v.to_string().contains("topsecret_codename"), "error quoted profile name: {v:#}");
}

#[test]
fn serve_ignores_profiles_and_matches_byte_for_byte() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["harbour plan", "answer about harbour"]);
    // Include a 1.1 MB line so a profile setting `limits.line_mb = 1` would visibly
    // drop this conversation and emit a warning if `serve` ever applied profiles.
    let big_pad = "a".repeat(1_100_000);
    home.claude("s2", "/work/shop", &[&format!("harbour {big_pad}")]);
    let ask = json!({"version": 1, "search": {"queries": ["harbour"]}}).to_string();
    let without = home.serve_raw(&[], ask.as_bytes());
    assert_eq!(without.code, 0, "{without:?}");
    let without_json: serde_json::Value = serde_json::from_str(&without.out).unwrap();
    assert_eq!(without_json["search"]["conversations"].as_array().unwrap().len(), 2);

    // Default profile in config (with limits.line_mb = 1) + THREADGREP_PROFILE env var.
    home.config(
        "profile = \"tiny\"\n\
         [profiles.tiny.limits]\n\
         line_mb = 1\n\
         [profiles.custom]\n\
         extends = \"thorough\"\n\
         [profiles.custom.search]\n\
         limit = 1\n",
    );
    let mut cmd = home.serve_command(&[]);
    cmd.env("THREADGREP_PROFILE", "custom")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), ask.as_bytes()).unwrap();
    let with: common::Run = child.wait_with_output().unwrap().into();
    assert_eq!(with.code, 0, "{with:?}");
    assert_eq!(with.out, without.out, "serve output differed with profiles in config");

    // --profile flag on serve is rejected with exit 2.
    let bad = home.run(&["--profile", "fast", "serve", "--home", home.dir.path().to_str().unwrap()]);
    assert_eq!(bad.code, 2, "{bad:?}");

    // Profile field in JSON request is rejected as bad_request.
    let bad_req = json!({"version": 1, "search": {"queries": ["harbour"], "profile": "fast"}}).to_string();
    let (v, code) = home.serve(&[], bad_req.as_bytes());
    assert_eq!(code, 2);
    assert_eq!(v["error"]["code"], "bad_request");
}

#[test]
fn wrong_profile_name_exits_with_code_2() {
    let home = Home::new();
    home.claude("s1", "/work/shop", &["harbour plan"]);
    for bad in ["wrok", "Fast", ""] {
        let run = home.run(&["--profile", bad, "harbour"]);
        assert_eq!(run.code, 2, "{bad:?}: {run:?}");
        assert!(!run.err.is_empty());
    }
}

#[test]
fn profile_over_ssh_sends_only_normal_search_fields() {
    // Record what the client sends over ssh when using a named profile.
    let home = Home::new();
    let dump = home.path("sent.json");
    let fake_ssh = home.write(
        "fake-ssh.sh",
        format!(
            "#!/bin/sh\ncat > '{}'\nprintf '{{\"version\":1,\"tool\":\"threadgrep 0.2.0\",\"search\":{{\"conversations\":[],\"searched\":{{\"conversations\":0,\"messages\":0,\"sources\":[],\"incomplete\":false,\"outside_folder\":0,\"unknown_folder\":0,\"warnings\":[]}}}}}}\\n'\n",
            dump.display()
        ),
    );
    std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();
    home.config(&format!(
        "[ssh]\nprogram = \"{}\"\n\
         [profiles.secret_label]\n\
         extends = \"fast\"\n\
         [profiles.secret_label.search]\n\
         limit = 4\n\
         [[hosts]]\n\
         name = \"remote1\"\n",
        fake_ssh.display()
    ));
    let run = home.run(&["--profile", "secret_label", "--host", "remote1", "harbour"]);
    assert_eq!(run.code, 1, "{run:?}");
    let sent = std::fs::read_to_string(&dump).unwrap();
    assert!(!sent.contains("secret_label"), "profile name leaked over ssh: {sent}");
    assert!(!sent.contains("\"profile\""), "profile field sent over ssh: {sent}");
    let req: serde_json::Value = serde_json::from_str(&sent).unwrap();
    assert_eq!(req["search"]["limit"], 4);
    assert_eq!(req["search"]["scoring"]["typos"], false);
}
