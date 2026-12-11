use serde_json::{json, Value};
use skills_manage_lib::db;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::{fs, path::Path, process::Command};

fn invoke(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_skillsctl"))
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .args(args)
        .output()
        .unwrap()
}

fn success(home: &Path, args: &[&str]) -> Value {
    let output = invoke(home, args);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

#[tokio::test]
async fn uses_home_database_and_configured_skill_directories() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let data = home.join(".skillsmanage");
    let database = data.join("db.sqlite");
    let vault = home.join("custom vault");
    let platform = home.join("custom claude");
    let target = platform.join("skills");
    let settings = platform.join("settings.json");
    let source = vault.join("my-skill").join("SKILL.md");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(source.parent().unwrap()).unwrap();
    fs::create_dir_all(&target).unwrap();
    fs::write(&source, "---\nname: my-skill\ndescription: Fixture\n---\n").unwrap();
    fs::write(
        &settings,
        r#"{"untouched":true,"skillOverrides":{"my-skill":"off"}}"#,
    )
    .unwrap();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&database)
                .create_if_missing(true),
        )
        .await
        .unwrap();
    db::init_database(&pool).await.unwrap();
    for (id, dir) in [("central", &vault), ("claude-code", &target)] {
        sqlx::query("UPDATE agents SET global_skills_dir = ? WHERE id = ?")
            .bind(dir.to_str().unwrap())
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
    db::upsert_skill(
        &pool,
        &db::Skill {
            id: "my-skill".into(),
            name: "my-skill".into(),
            description: None,
            file_path: source.to_string_lossy().into_owned(),
            canonical_path: Some(source.parent().unwrap().to_string_lossy().into_owned()),
            is_central: true,
            source: None,
            content: None,
            scanned_at: "2026-01-01T00:00:00Z".into(),
        },
    )
    .await
    .unwrap();
    pool.close().await;

    let list = success(&home, &["list"]);
    assert_eq!(
        list["skills"][0],
        json!({"id":"my-skill","name":"my-skill","agents":[]})
    );
    let args = ["install", "my-skill", "--agent", "claude-code", "--manual"];
    let installed = target.join("my-skill").join("SKILL.md");
    assert!(!invoke(&home, &args).status.success());
    assert!(!installed.exists());
    fs::write(&settings, r#"{"untouched":true}"#).unwrap();
    success(&home, &args);
    assert!(installed.is_file());
    let doc: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
    assert_eq!(doc["untouched"], true);
    assert_eq!(doc["skillOverrides"]["my-skill"], "user-invocable-only");
    let list = success(
        &home,
        &[
            "--db",
            "~/.skillsmanage/db.sqlite",
            "list",
            "--agent",
            "claude-code",
        ],
    );
    assert_eq!(list["skills"][0]["agents"], json!(["claude-code"]));
    success(&home, &["uninstall", "my-skill", "--agent", "claude-code"]);
    assert!(!installed.exists());
    assert!(source.is_file());
}
