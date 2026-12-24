use super::*;

#[tokio::test]
async fn terminal_add_edit_env_and_confirmed_removal() {
    let home = Home::new();
    terminal(
        &home,
        "add",
        &[
            "Work",
            "me@example.org",
            "127.0.0.1",
            "TLS",
            "12345",
            "",
            "LOGIN",
            "custom_user",
            ":env",
            "N",
            "alias@example.org",
            "audit@example.org",
            "Y",
            "Gesendet",
            "save",
        ],
    )
    .await;
    // Change only the port. The stored username and :env password must survive.
    terminal(
        &home,
        "edit Work",
        &[
            "", "", "", "1993", "", "", "", "", "", "", "", "", "", "save",
        ],
    )
    .await;
    let (child, client) = home.client(None).await;
    let list = call(&client, "list_accounts", json!({})).await;
    assert_eq!(list["accounts"][0]["port"], 1993);
    assert_eq!(list["accounts"][0]["user"], "custom_user");
    let missing = call(&client, "list_folders", json!({})).await;
    assert_eq!(missing["code"], "missing_credential");
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("IMAP_MCP_ACCOUNT_WORK_IMAP_PASSWORD")
    );
    close(child, client).await;
    for answer in ["incorrect", "Work"] {
        let mut p = home
            .command()
            .args(["remove", "Work"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        p.stdin
            .take()
            .unwrap()
            .write_all(format!("{answer}\n").as_bytes())
            .await
            .unwrap();
        assert_eq!(p.wait().await.unwrap().success(), answer == "Work");
        let list = home.command().arg("list").output().await.unwrap();
        assert!(list.status.success());
        assert_eq!(list.stdout.is_empty(), answer == "Work");
    }
}

#[tokio::test]
async fn xdg_paths_isolate_stores_and_leave_existing_parent_permissions_alone() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    home.add(1).await;
    let fallback = home.root.path().join(".config/rust-mail-mcp");
    assert!(fallback.join("accounts.enc").is_file());
    assert!(fallback.join("accounts.key").is_file());
    let isolated = home.root.path().join("custom");
    fs::create_dir(&isolated).unwrap();
    fs::set_permissions(&isolated, fs::Permissions::from_mode(0o755)).unwrap();
    let result = home
        .command()
        .arg("list")
        .env("XDG_CONFIG_HOME", &isolated)
        .output()
        .await
        .unwrap();
    assert!(result.status.success() && result.stdout.is_empty());
    assert_eq!(
        fs::metadata(&isolated).unwrap().permissions().mode() & 0o777,
        0o755
    );
    let path = isolated.join("rust-mail-mcp");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for invalid in ["", "relative"] {
        let result = home
            .command()
            .arg("list")
            .env("XDG_CONFIG_HOME", invalid)
            .output()
            .await
            .unwrap();
        assert!(result.status.success());
        assert!(String::from_utf8_lossy(&result.stdout).contains("Work"));
    }
    assert!(!home.root.path().join("relative").exists());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    let result = home
        .command()
        .arg("list")
        .env("XDG_CONFIG_HOME", &isolated)
        .output()
        .await
        .unwrap();
    assert!(!result.status.success());
}

#[tokio::test]
async fn delete_previews_require_an_unambiguous_account_and_echo_the_exact_selection() {
    let home = Home::new();
    home.add(1).await;
    let mut other = Fixture::new(1);
    other.name = "Other";
    other.save(&home).await;
    let (child, c) = home.client(Some("list_accounts,bulk_delete")).await;
    let accounts = call(&c, "list_accounts", json!({})).await;
    let work = accounts["accounts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Work")
        .unwrap();
    let id = work["id"].as_str().unwrap();
    let preview = |name| {
        call(
            &c,
            "bulk_delete",
            json!({"accountId":id,"accountName":name,"uids":[42,"3",9],"dryRun":true}),
        )
    };
    let missing = call(&c, "bulk_delete", json!({"uids":[1],"dryRun":true})).await;
    assert_eq!(missing["code"], "invalid_request");
    assert_eq!(preview("Other").await["code"], "invalid_request");
    let result = preview("Work").await;
    assert_eq!(result["accountId"], id);
    assert_eq!(result["uids"], json!([42, 3, 9]));
    assert_eq!(result["dryRun"], true);
    assert_eq!(result["deleted"], 0);
    close(child, c).await;
}
