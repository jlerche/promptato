use super::*;

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "Fixture failures should fail this existing test at the assertion site."
)]
fn only_https_connector_install_links_without_credentials_are_offered() {
    let connector = |link| {
        read_connector(&json!({"id": "example", "name": "Example", "installUrl": link})).unwrap()
    };
    let valid = connector("https://example.com/install");
    assert!(!valid.accessible);
    assert!(valid.enabled);
    assert_eq!(valid.install_url.unwrap().as_str(), "https://example.com/install");
    for link in [
        "file:///tmp/setup",
        "custom://example.com/install",
        "http://example.com/install",
        "https://user@example.com/install",
        "malformed",
    ] {
        assert!(connector(link).install_url.is_none(), "{link}");
    }
}

#[test]
fn each_turn_uses_its_explicit_permissions() {
    assert_eq!(
        Permissions::default().turn_policy(),
        ("never", json!({"type":"readOnly","networkAccess":false}))
    );
    assert_eq!(
        Permissions::ProjectWrites(PathBuf::from("/project")).turn_policy(),
        (
            "on-request",
            json!({"type":"workspaceWrite","writableRoots":["/project"],
            "excludeSlashTmp":true,"excludeTmpdirEnvVar":true,"networkAccess":false})
        )
    );
    assert_eq!(
        Permissions::FullAccess.turn_policy(),
        ("never", json!({"type":"dangerFullAccess"}))
    );
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "Fixture failures should fail this existing test at the assertion site."
)]
fn project_approvals_preserve_ids_and_can_only_be_answered_once() {
    future::block_on(async {
        let root = std::env::current_dir().unwrap();
        let mut output = Vec::new();
        let (updates, events) = async_channel::unbounded();
        let mut rpc = Rpc::new(&mut output);
        rpc.review = Review {
            thread: Some("thread".into()),
            turn: Some("turn".into()),
            root: Some(root.clone()),
            ..Review::default()
        };
        for item in ["edit", "other", "outside"] {
            rpc.observe_review(&updates, &json!({
                "method": "item/started", "params": {"threadId": "thread", "turnId": "turn", "item": {
                    "type": "fileChange", "id": item, "changes": [{
                        "path": "README.md", "diff": "@@ -1 +1 @@\n-before\n+after\n",
                        "kind": {"type": "update", "move_path": if item == "outside" { json!("../README.md") } else { Value::Null }}
                    }]
                }}
            })).unwrap();
            rpc.answer_request(
                &updates,
                json!(item),
                "item/fileChange/requestApproval",
                &json!({
                    "threadId": "thread", "turnId": "turn", "itemId": item
                }),
            )
            .await
            .unwrap();
        }
        assert!(
            matches!(events.try_recv().unwrap(), Update::Approvals(approvals) if approvals.len() == 1 && approvals[0].files.len() == 1)
        );
        assert!(
            matches!(events.try_recv().unwrap(), Update::Approvals(approvals) if approvals.len() == 2)
        );
        rpc.decide(&updates, json!("edit"), "accept").await.unwrap();
        rpc.cancel_approvals(&updates).await.unwrap();
        rpc.cancel_approvals(&updates).await.unwrap();
        let messages: Vec<Value> = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            messages,
            vec![
                json!({"id":"outside","result":{"decision":"decline"}}),
                json!({"id":"edit","result":{"decision":"accept"}}),
                json!({"id":"other","result":{"decision":"cancel"}}),
            ]
        );
    });
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "Fixture failures should fail this existing test at the assertion site."
)]
#[expect(
    clippy::cognitive_complexity,
    reason = "Keep the existing state transitions together while adopting the lint policy."
)]
fn coalesces_deltas_and_carries_pending_changes_into_completion() {
    let (updates, events) = async_channel::unbounded();
    let mut turn = Turn {
        thread: "chat".into(),
        id: "turn".into(),
        frame: 42,
        pending: Vec::new(),
        patches: Vec::new(),
        write_root: None,
        has_unified_diff: false,
        item: None,
        interrupt: None,
        deadline: Instant::now() + TURN_TIMEOUT,
    };
    for delta in ["one", " two"] {
        assert!(!turn.message(&updates, &json!({
            "method": "item/agentMessage/delta",
            "params": {"threadId": "chat", "turnId": "turn", "itemId": "reply", "delta": delta}
        })).unwrap());
    }
    assert!(matches!(events.try_recv().unwrap(), Update::FrameNeeded(42)));
    assert!(events.is_empty());
    turn.flush(&updates).unwrap();
    assert!(matches!(
        events.try_recv().unwrap(),
        Update::Stream(changes) if matches!(changes.as_slice(),
            [StreamChange::Append(text)] if text == "one two")
    ));
    turn.message(
        &updates,
        &json!({
            "method": "item/completed",
            "params": {"threadId": "chat", "turnId": "turn",
                "item": {"id": "reply", "type": "agentMessage", "text": "one two"}}
        }),
    )
    .unwrap();
    assert!(matches!(events.try_recv().unwrap(), Update::FrameNeeded(42)));
    assert!(
        turn.message(
            &updates,
            &json!({
                "method": "turn/completed",
                "params": {"threadId": "chat", "turn": {"id": "turn", "status": "completed"}}
            })
        )
        .unwrap()
    );
    assert!(matches!(
        events.try_recv().unwrap(),
        Update::TurnEnded { tail, notice: None } if matches!(tail.as_slice(),
            [StreamChange::Complete(Some(text))] if text == "one two")
    ));
    assert!(matches!(
        events.try_recv().unwrap(),
        Update::PredictionCandidate(source) if source.thread == "chat" && source.turn == "turn"
    ));
    assert!(events.is_empty());
}

#[test]
#[expect(
    clippy::unwrap_used,
    reason = "Fixture failures should fail this existing test at the assertion site."
)]
fn replies_to_server_request_while_login_is_pending() {
    future::block_on(async {
        let mut output = Vec::new();
        let mut rpc = Rpc::new(&mut output);
        let (statuses, updates) = async_channel::unbounded();
        let phase = rpc
            .request("account/login/start", json!({"type": "chatgptDeviceCode"}), Reply::StartLogin)
            .await
            .unwrap();
        let phase = handle_message(
            &mut rpc,
            &statuses,
            phase,
            json!({"id": "server-1", "method": "item/tool/call", "params": {}}),
        )
        .await
        .unwrap();
        let phase = handle_message(
            &mut rpc,
            &statuses,
            phase,
            json!({"id": 1, "result": {
                "type": "chatgptDeviceCode", "verificationUrl": VERIFICATION_URL,
                "loginId": "login-1", "userCode": "TEST-CODE"
            }}),
        )
        .await
        .unwrap();
        assert!(
            matches!(updates.try_recv().unwrap(), Update::Account(Status::Verify { code }) if code == "TEST-CODE")
        );
        let phase = handle_message(
            &mut rpc,
            &statuses,
            phase,
            json!({"method": "account/login/completed", "params": {
                "loginId": "login-1", "success": true
            }}),
        )
        .await
        .unwrap();
        let phase = handle_message(
            &mut rpc,
            &statuses,
            phase,
            json!({"id": 2, "result": {"account": {
                "type": "chatgpt", "email": "example@example.com", "planType": "plus"
            }}}),
        )
        .await
        .unwrap();
        assert!(matches!(phase, Phase::SignedIn));
        assert!(
            matches!(updates.try_recv().unwrap(), Update::Account(Status::SignedIn { plan, .. }) if plan == "plus")
        );

        let messages: Vec<Value> = std::str::from_utf8(&output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["id"], "server-1");
        assert_eq!(messages[1]["result"]["success"], false);
        assert_eq!(messages[2]["method"], "account/read");
    });
}

#[test]
fn steering_replies_only_match_the_outstanding_request() -> Result<()> {
    let (updates, events) = async_channel::unbounded();
    let mut rpc = Rpc::new(Vec::new());
    rpc.steer = Some((42, Instant::now() + RPC_TIMEOUT));
    assert!(!rpc.handle_steer(&updates, &json!({"id": 41, "result": {}}))?);
    assert!(!rpc.handle_steer(&updates, &json!({"id": 42, "method": "item/tool/call"}))?);
    assert!(events.is_empty());

    let rejected = json!({"id": 42, "error": {"message": "Turn already ended"}});
    assert!(rpc.handle_steer(&updates, &rejected)?);
    assert!(
        matches!(events.try_recv()?, Update::Steered(Err(error)) if error == "Turn already ended")
    );
    assert!(!rpc.handle_steer(&updates, &rejected)?);

    rpc.steer = Some((43, Instant::now() + RPC_TIMEOUT));
    assert!(rpc.handle_steer(&updates, &json!({"id": 43, "result": {"turnId": "turn"}}))?);
    assert!(matches!(events.try_recv()?, Update::Steered(Ok(()))));
    Ok(())
}

#[test]
fn chat_history_preserves_model_and_effort_when_codex_provides_them() -> anyhow::Result<()> {
    let chat = super::read_conversation(&json!({
        "thread": {"turns": [], "model": "saved-model", "reasoningEffort": "high"}
    }))?;
    assert_eq!(chat.model.model.as_deref(), Some("saved-model"));
    assert_eq!(chat.model.effort.as_deref(), Some("high"));

    let older = super::read_conversation(&json!({"thread": {"turns": []}}))?;
    assert_eq!(older.model.model, None);
    assert_eq!(older.model.effort, None);
    Ok(())
}

#[test]
fn reopened_chat_uses_its_latest_completed_turn_for_predictions() -> Result<()> {
    let chat = super::read_conversation(&json!({"thread": {"turns": [
        {"id": "older", "status": "completed"},
        {"id": "latest-completed", "status": "completed"},
        {"id": "failed", "status": "failed"}
    ]}}))?;
    assert_eq!(chat.latest_completed_turn.as_deref(), Some("latest-completed"));

    let chat = super::read_conversation(&json!({"thread": {"turns": [
        {"id": "in-progress", "status": "inProgress"}
    ]}}))?;
    assert_eq!(chat.latest_completed_turn, None);
    Ok(())
}

#[test]
fn chat_history_keeps_activity_order_and_uses_only_the_reasoning_summary() -> Result<()> {
    let chat = super::read_conversation(&json!({"thread": {"turns": [{"items": [
        {"type": "reasoning", "id": "think", "summary": ["Check the files"], "content": ["hidden"]},
        {"type": "commandExecution", "id": "command", "status": "declined", "command": "cargo fmt --check"},
        {"type": "mcpToolCall", "id": "mcp", "status": "failed", "server": "fixture", "tool": "lookup"},
        {"type": "agentMessage", "id": "reply", "text": "Done"}
    ]}]}}))?;
    let ids: Vec<_> =
        chat.messages.iter().filter_map(|message| message.item_id.as_deref()).collect();
    assert_eq!(ids, ["think", "command", "mcp", "reply"]);
    let mut activities = chat.messages.iter().filter_map(|message| message.activity.as_ref());
    let Some(thinking) = activities.next() else { anyhow::bail!("Missing thinking activity") };
    assert_eq!(thinking.summary.values().collect::<Vec<_>>(), ["Check the files"]);
    let Some(command) = activities.next() else { anyhow::bail!("Missing command activity") };
    assert!(command.status == super::activity::ActivityStatus::Declined);
    let Some(mcp) = activities.next() else { anyhow::bail!("Missing MCP activity") };
    assert_eq!(mcp.detail.as_deref(), Some("fixture · lookup"));
    assert!(mcp.status == super::activity::ActivityStatus::Failed);
    Ok(())
}

#[test]
fn active_writer_error_tells_the_user_the_draft_is_preserved() {
    let error =
        json!({"message": "thread-store conflict: thread test already has an active writer"});
    let notice = super::turn_start_error(&error, -32603);
    assert!(notice.contains("in use by another Codex session"));
    assert!(notice.contains("Your draft is still here"));
}
