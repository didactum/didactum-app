use super::*;

const BASE: &str = "http://127.0.0.1:18420";
const MODEL: &str = "mlx-community/Qwen3.5-9B-4bit";

fn provider(model: &str) -> Provider {
    Provider { base_url: BASE.into(), engine_url: Some("http://127.0.0.1:8094".into()), model_id: model.into(), context_tokens: 131_072, vision: true }
}

struct Mac {
    _temp: tempfile::TempDir,
    env: AgentEnv,
}

fn mac() -> Mac {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let env = AgentEnv {
        bin_dirs: vec![home.join("bin")],
        app_dirs: vec![home.join("Applications")],
        backups: temp.path().join("support/enrollments"),
        home,
    };
    Mac { _temp: temp, env }
}

impl Mac {
    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let path = self.env.home.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.env.home.join(relative)).unwrap()
    }

    fn enroll(&self, id: &str) -> AgentStatus {
        enroll_coding_agent(&self.env, id, &provider(MODEL)).unwrap_or_else(|e| panic!("{id}: {}", e.message))
    }

    fn disenroll(&self, id: &str) -> Restored {
        disenroll_coding_agent(&self.env, id, BASE).unwrap_or_else(|e| panic!("{id}: {}", e.message))
    }
}

/// One hand-written file per agent, with comments and unrelated settings to lose.
const FIXTURES: [(&str, &str, &str); 13] = [
    ("pi", ".pi/agent/models.json", "{\n  \"providers\": {\n    \"other\": { \"baseUrl\": \"http://x\" }\n  }\n}\n"),
    ("omp", ".omp/agent/models.yml", "# mine\nproviders:\n  other:\n    baseUrl: http://x  # keep\n"),
    ("claude", ".claude/settings.json", "{\n  \"theme\": \"dark\",\n  \"env\": {\n    \"ANTHROPIC_MODEL\": \"opus\"\n  }\n}\n"),
    ("codex", ".codex/config.toml", "# keep me\nmodel = \"gpt-x\"  # default\n\n[tui]\nnotifications = true\n"),
    ("opencode", ".config/opencode/opencode.jsonc", "{\n  // keep: team formatter settings\n  \"providers\": {\n    \"other\": {}\n  },\n}\n"),
    ("zed", ".config/zed/settings.json", "// Zed settings\n{\n  \"theme\": \"One\",\n  // Agent panel\n  \"language_models\": {}\n}\n"),
    ("continue", ".continue/config.yaml", "name: mine\nversion: 1.0.0\nschema: v1\nmodels:\n- name: cloud\n  provider: anthropic\n  model: x\n# trailing note\ncontext:\n  - provider: code\n"),
    ("aider", ".aider.conf.yml", "# my aider\nauto-commits: false\nmodel: sonnet\n"),
    ("cline", ".cline/data/settings/providers.json", "{\n  \"version\": 1,\n  \"lastUsedProvider\": \"anthropic\",\n  \"providers\": {}\n}\n"),
    ("cursor", ".cursor/mcp.json", "{\n  \"mcpServers\": {\n    \"gh\": { \"command\": \"gh\" }\n  }\n}\n"),
    ("agy", ".gemini/config/mcp_config.json", "{\n  \"mcpServers\": {\n    \"docs\": { \"url\": \"https://x/mcp\" }\n  }\n}\n"),
    ("hermes", ".hermes/config.yaml", "# mine\nmodel:\n  default: cloud\nproviders:\n  other:\n    api: http://x  # keep\ntoolsets:\n- web\n"),
    ("windsurf", ".codeium/windsurf/mcp_config.json", "{\"mcpServers\":{}}"),
];

#[test]
fn every_agent_enrolls_without_losing_settings_and_restores_byte_for_byte() {
    for (id, path, original) in FIXTURES {
        let mac = mac();
        mac.write(path, original);
        let status = mac.enroll(id);
        assert!(status.detected && status.enrolled, "{id}: {status:?}");
        assert!(status.diff.contains("127.0.0.1:18420"), "{id}: {}", status.diff);
        let written = mac.read(path);
        for line in original.lines().filter(|l| l.contains('#') && !l.contains("model:") || l.contains("//")) {
            let comment = &line[line.find('#').or_else(|| line.find("//")).unwrap()..];
            assert!(written.contains(comment), "{id} lost {comment}: {written}");
        }
        let kept = mac.env.backups.join(id).join(format!("{}.orig", path.rsplit('/').next().unwrap()));
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), original, "{id}: backup");

        // Again: nothing changes, and the true original is still the backup.
        mac.enroll(id);
        assert_eq!(mac.read(path), written, "{id}: enroll twice");
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), original, "{id}");

        assert_eq!(mac.disenroll(id), Restored::Exact, "{id}");
        assert_eq!(mac.read(path), original, "{id}: restore");
    }
}

#[test]
fn a_file_we_created_is_removed_again() {
    for (id, dir, path) in [
        ("claude", ".claude", ".claude/settings.json"),
        ("codex", ".codex", ".codex/config.toml"),
        ("continue", ".continue", ".continue/config.yaml"),
        ("omp", ".omp/agent", ".omp/agent/models.yml"),
        ("aider", "bin", ".aider.conf.yml"),
    ] {
        let mac = mac();
        std::fs::create_dir_all(mac.env.home.join(dir)).unwrap();
        if id == "aider" {
            mac.write("bin/aider", "#!/bin/sh\n");
        }
        let status = mac.enroll(id);
        assert!(status.enrolled && status.diff.contains("127.0.0.1:18420"), "{id}: {status:?}");
        assert_eq!(mac.disenroll(id), Restored::Removed, "{id}");
        assert!(!mac.env.home.join(path).exists(), "{id}");
    }
}

#[test]
fn edits_made_after_enrolling_survive_turning_the_agent_off() {
    let mac = mac();
    let path = ".claude/settings.json";
    mac.write(path, "{\n  \"env\": {\n    \"ANTHROPIC_MODEL\": \"opus\"\n  }\n}\n");
    mac.enroll("claude");
    let edited = mac.read(path).replacen('{', "{\n  \"theme\": \"light\",", 1);
    mac.write(path, &edited);

    assert_eq!(mac.disenroll("claude"), Restored::Edited);
    let doc: Value = serde_json::from_str(&mac.read(path)).unwrap();
    assert_eq!(doc["theme"], "light");
    assert_eq!(doc["env"]["ANTHROPIC_MODEL"], "opus");
    assert!(doc["env"].get("ANTHROPIC_BASE_URL").is_none());

    // A choice made after enrolling is the user's, not ours to take back.
    let toml = ".codex/config.toml";
    mac.write(toml, "model = \"old\"\n");
    mac.enroll("codex");
    let chosen = mac.read(toml).replace(MODEL, "newer");
    mac.write(toml, &chosen);
    assert_eq!(mac.disenroll("codex"), Restored::Edited);
    let after = mac.read(toml);
    assert!(after.contains("model = \"newer\""), "{after}");
    assert!(!after.contains("127.0.0.1") && !after.contains("model_provider"), "{after}");
}

#[test]
fn a_second_session_backs_up_the_file_as_it_is_then() {
    let mac = mac();
    let path = ".cursor/mcp.json";
    mac.write(path, "{\"mcpServers\":{}}");
    mac.enroll("cursor");
    mac.disenroll("cursor");
    let newer = "{\"mcpServers\":{\"new\":{\"command\":\"x\"}}}";
    mac.write(path, newer);
    mac.enroll("cursor");
    assert_eq!(mac.disenroll("cursor"), Restored::Exact);
    assert_eq!(mac.read(path), newer);
    // The first session's original is kept, not overwritten.
    assert_eq!(std::fs::read_dir(mac.env.backups.join("cursor/history")).unwrap().count(), 2);
}

#[test]
fn unreadable_files_are_left_alone() {
    for (id, path, broken) in [
        ("claude", ".claude/settings.json", "{ \"env\": "),
        ("codex", ".codex/config.toml", "model = "),
        ("omp", ".omp/agent/models.yml", "providers: {other: {a: 1}}\n"),
    ] {
        let mac = mac();
        mac.write(path, broken);
        assert!(enroll_coding_agent(&mac.env, id, &provider(MODEL)).is_err(), "{id}");
        assert_eq!(mac.read(path), broken, "{id}");
    }
}

#[test]
fn a_symlinked_dotfile_stays_a_link_and_keeps_its_mode() {
    let mac = mac();
    let real = mac.write("dotfiles/codex.toml", "a = 1\n");
    std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
    std::fs::create_dir_all(mac.env.home.join(".codex")).unwrap();
    let link = mac.env.home.join(".codex/config.toml");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    mac.enroll("codex");
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert!(std::fs::read_to_string(&real).unwrap().contains("18420"));
    assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
}

#[test]
fn a_link_to_nothing_is_refused_and_left_alone() {
    let mac = mac();
    let link = mac.env.home.join(".codex/config.toml");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(mac.env.home.join("gone.toml"), &link).unwrap();
    let error = enroll_coding_agent(&mac.env, "codex", &provider(MODEL)).unwrap_err();
    assert!(error.message.contains("gone.toml"), "{}", error.message);
    assert!(disenroll_coding_agent(&mac.env, "codex", BASE).is_err());
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
    assert!(!mac.env.home.join("gone.toml").exists());
}

#[test]
fn a_model_switch_reaches_connected_agents_and_still_restores_the_original() {
    let mac = mac();
    let (_, path, original) = FIXTURES[2];
    mac.write(path, original);
    mac.enroll("claude");
    // Until it is refreshed, the preview says what the file says.
    let stale = detect_coding_agents(&mac.env, &provider("org/Next-8B"));
    let stale = &stale.iter().find(|a| a.id == "claude").unwrap().diff;
    assert!(stale.contains(MODEL) && !stale.contains("org/Next-8B"), "{stale}");

    assert!(refresh_enrolled(&mac.env, &provider("org/Next-8B")).is_empty());
    assert!(mac.read(path).contains("org/Next-8B"));
    assert_eq!(enrolled_ids(&mac.env, BASE), ["claude"]);
    assert_eq!(mac.disenroll("claude"), Restored::Exact);
    assert_eq!(mac.read(path), original);
}

#[test]
fn opencode_files_written_for_version_one_keep_their_shape() {
    let mac = mac();
    let path = ".config/opencode/opencode.jsonc";
    mac.write(path, "{ \"provider\": {} }");
    mac.enroll("opencode");
    let doc = formats::parse(Format::Jsonc, &mac.read(path)).unwrap();
    assert!(doc.get("providers").is_none(), "{doc}");
    assert_eq!(doc["provider"][brand::SLUG]["options"]["baseURL"], format!("{BASE}/v1"));
}

#[test]
fn an_entry_of_the_persons_own_counts_and_is_never_taken_out() {
    for (id, path, text, name) in [
        ("pi", ".pi/agent/models.json", r#"{"providers":{"far":{"baseUrl":"http://192.0.2.7:8094/v1"},"dade":{"baseUrl":"http://localhost:8094/v1"}}}"#, "dade"),
        ("opencode", ".config/opencode/opencode.jsonc", r#"{"provider":{"omlx":{"options":{"baseURL":"http://[::1]:8094/v1/"}}}}"#, "omlx"),
        ("codex", ".codex/config.toml", "[model_providers.mine]\nbase_url = \"http://127.0.0.1:18420/v1\"\n", "mine"),
        ("hermes", ".hermes/config.yaml", "providers:\n  router:\n    base_url: http://127.0.0.1:8094/v1\n", "router"),
        ("claude", ".claude/settings.json", r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:8094"}}"#, "localhost:8094"),
    ] {
        let mac = mac();
        mac.write(path, text);
        let all = detect_coding_agents(&mac.env, &provider(MODEL));
        let agent = all.iter().find(|a| a.id == id).unwrap();
        assert_eq!((agent.enrolled, agent.via.as_deref()), (false, Some(name)), "{id}");
        // It takes no place on the plan, and turning the agent off leaves it alone.
        assert!(enrolled_ids(&mac.env, BASE).is_empty(), "{id}");
        mac.disenroll(id);
        assert_eq!(mac.read(path), text, "{id}");
        assert_eq!(in_use(&mac.env, BASE), id == "codex", "{id}");
    }
    let mac = mac();
    mac.write(".pi/agent/models.json", r#"{"providers":{"far":{"baseUrl":"http://192.0.2.7:8094/v1"}}}"#);
    assert!(detect_coding_agents(&mac.env, &provider(MODEL)).iter().all(|a| a.via.is_none()));
}

#[test]
fn opencode_is_read_from_the_file_it_is_configured_in() {
    let (jsonc, json) = (".config/opencode/opencode.jsonc", ".config/opencode/opencode.json");
    let own = r#"{"provider":{"dade":{"options":{"baseURL":"http://127.0.0.1:8094/v1"}}}}"#;
    for unrelated in ["", "// nothing yet\n", r#"{"theme":"dark"}"#] {
        let mac = mac();
        mac.write(jsonc, unrelated);
        mac.write(json, own);
        let status = mac.enroll("opencode");
        assert!(status.enrolled && status.config_path.ends_with("opencode.json"), "{status:?}");
        assert!(mac.read(json).contains("\"dade\""));
        assert_eq!(mac.disenroll("opencode"), Restored::Exact);
        assert_eq!((mac.read(jsonc).as_str(), mac.read(json).as_str()), (unrelated, own));
    }
}

#[test]
fn the_preview_hides_secrets_and_nothing_is_written_by_looking() {
    let mac = mac();
    let path = ".claude/settings.json";
    let original = "{\n  \"env\": {\n    \"GITHUB_TOKEN\": \"tok_example_0123456789abcdef\"\n  }\n}\n";
    mac.write(path, original);
    let all = detect_coding_agents(&mac.env, &provider(MODEL));
    let claude = all.iter().find(|a| a.id == "claude").unwrap();
    assert!(claude.diff.contains("ANTHROPIC_BASE_URL"), "{}", claude.diff);
    assert!(!claude.diff.contains("tok_example"), "{}", claude.diff);
    assert!(claude.diff.contains("\"••••\",\n"), "the added comma shows: {}", claude.diff);
    assert_eq!(mac.read(path), original);
    assert!(!mac.env.backups.exists());
    let windsurf = all.iter().find(|a| a.id == "windsurf").unwrap();
    assert!(!windsurf.detected && windsurf.diff.is_empty());
    assert!(enroll_coding_agent(&mac.env, "windsurf", &provider(MODEL)).is_err());
}

#[test]
fn iso_stamps_are_calendar_dates() {
    assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
    assert_eq!(iso_utc(1_709_210_096), "2024-02-29T12:34:56Z");
}
