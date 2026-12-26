//! Agents that reach the conversation GUI only through the Agent Client Protocol.
use super::*;
use kiln_common::agents::Agent;

fn initialized(agent: Agent, resume: Option<&str>, result: Value) -> (Adapter, Effects) {
    let mut a = Adapter::new(Tool::Other(agent), "/tmp".into(), resume.map(str::to_owned));
    a.start();
    let effects = a.ingest(json!({"id":"initialize","result":result})).unwrap();
    (a, effects)
}
fn ready() -> Adapter {
    let (mut a, _) = initialized(Agent::OpenCode, None, json!({"protocolVersion":1,"agentCapabilities":{}}));
    a.ingest(json!({"id":"session","result":{"sessionId":"ses_1"}})).unwrap();
    a
}
fn submit(a: &mut Adapter) -> Effects {
    a.command(&Command::Submit { text: "hello".into(), attachments: vec![], model: None }, "fixture").unwrap()
}

#[test]
fn every_agent_starts_its_protocol_server_and_opens_a_session() {
    for &agent in Agent::ALL {
        let Some(acp) = &agent.spec().acp else { continue };
        let (a, effects) = initialized(agent, None, json!({"protocolVersion":1,"agentCapabilities":{}}));
        assert_eq!(a.arguments(), acp.args);
        assert_eq!(effects.writes[0]["method"], "session/new", "{agent:?}");
    }
}

#[test]
fn a_saved_login_is_used_before_the_session_opens() {
    let methods = json!({"protocolVersion":1,"agentCapabilities":{},"authMethods":[{"id":"grok.com"},{"id":"cached_token"}]});
    let (mut a, effects) = initialized(Agent::Grok, None, methods.clone());
    assert_eq!(effects.writes.len(), 1);
    assert_eq!(effects.writes[0]["method"], "authenticate");
    assert_eq!(effects.writes[0]["params"]["methodId"], "cached_token");
    let opened = a.ingest(json!({"id":"authenticate","result":{}})).unwrap();
    assert_eq!(opened.writes[0]["method"], "session/new");
    // Nothing is chosen for an agent whose methods would open a browser.
    let (_, effects) = initialized(Agent::OpenCode, None, methods);
    assert_eq!(effects.writes[0]["method"], "session/new");
}

#[test]
fn a_missing_login_asks_the_user_to_sign_in() {
    for (id, code) in [("session", -32000), ("authenticate", -32603)] {
        let (mut a, _) = initialized(Agent::Grok, None, json!({"protocolVersion":1,"agentCapabilities":{},"authMethods":[{"id":"cached_token"}]}));
        let error = a.ingest(json!({"id":id,"error":{"code":code,"message":"Authentication required"}})).err().unwrap();
        assert_eq!(error.to_string(), SIGN_IN_REQUIRED);
    }
}

#[test]
fn a_conversation_is_reopened_with_the_method_the_agent_offers() {
    for (capabilities, method) in [
        (json!({"loadSession":true}), "session/load"),
        (json!({"sessionCapabilities":{"resume":{}}}), "session/resume"),
    ] {
        let (_, effects) = initialized(Agent::OpenCode, Some("ses_1"), json!({"protocolVersion":1,"agentCapabilities":capabilities}));
        assert_eq!(effects.writes[0]["method"], method);
        assert_eq!(effects.writes[0]["params"]["sessionId"], "ses_1");
    }
    let mut a = Adapter::new(Tool::Other(Agent::OpenCode), "/tmp".into(), Some("ses_1".into()));
    assert!(a.ingest(json!({"id":"initialize","result":{"protocolVersion":1,"agentCapabilities":{}}})).is_err());
}

#[test]
fn a_subagent_session_adds_no_text_but_may_ask_for_permission() {
    let mut a = ready();
    submit(&mut a);
    let update = |session: &str| json!({"method":"session/update","params":{"sessionId":session,"update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}}});
    assert!(a.ingest(update("ses_child")).unwrap().events.is_empty());
    assert!(!a.ingest(update("ses_1")).unwrap().events.is_empty());
    let asked = a.ingest(json!({"id":7,"method":"session/request_permission","params":{"sessionId":"ses_child","toolCall":{"toolCallId":"t","title":"bash"},"options":[{"optionId":"once","name":"Allow","kind":"allow_once"}]}})).unwrap();
    assert!(!asked.events.iter().any(|event| matches!(event, Event::Tool(_))), "no card that never finishes");
    let request = asked.events.iter().find_map(|event| match event { Event::Request(request) => Some(request.id.clone()), _ => None }).unwrap();
    let answer = a.command(&Command::Respond { request_id: request, decision: Decision::Allow, answers: Default::default() }, "fixture").unwrap();
    assert_eq!((&answer.writes[0]["id"], &answer.writes[0]["result"]["outcome"]["optionId"]), (&json!(7), &json!("once")));
    // The dedicated integration still treats another session as a fault.
    let mut agy = Adapter::new(Tool::Antigravity, "/tmp".into(), Some("mine".into()));
    assert!(agy.ingest(update("ses_child")).is_err());
}

#[test]
fn vendor_notifications_are_ignored() {
    let mut a = ready();
    let effects = a.ingest(json!({"jsonrpc":"2.0","method":"_kiro.dev/metadata","params":{"sessionId":"ses_1"}})).unwrap();
    assert!(effects.writes.is_empty() && !effects.events.iter().any(|event| matches!(event, Event::Error(_))));
}

#[test]
fn a_failed_turn_is_reported_and_leaves_the_conversation_ready() {
    let mut a = ready();
    submit(&mut a);
    let failed = a.ingest(json!({"id":"prompt","error":{"code":-32603,"message":"Rate limit reached"}})).unwrap();
    assert!(failed.accepted);
    assert!(failed.events.iter().any(|event| matches!(event, Event::Error(text) if text == "OpenCode: Rate limit reached")));
    assert!(submit(&mut a).writes.iter().any(|v| v["method"] == "session/prompt"));
    let refused = a.ingest(json!({"id":"prompt","error":{"code":-32000,"message":"Authentication required"}})).unwrap();
    assert!(refused.events.iter().any(|event| matches!(event, Event::Error(text) if text == SIGN_IN_REQUIRED)));
}

#[test]
fn a_message_queued_during_a_turn_is_sent_when_that_turn_fails() {
    let mut a = ready();
    submit(&mut a);
    let follow_up = Command::Submit { text: "follow-up".into(), attachments: vec![], model: None };
    let queued = a.command(&follow_up, "fixture").unwrap();
    assert!(!queued.writes.iter().any(|v| v["method"] == "session/prompt"));
    let failed = a.ingest(json!({"id":"prompt","error":{"code":-32603,"message":"Rate limit reached"}})).unwrap();
    assert!(failed.events.iter().any(|event| matches!(event, Event::Error(_))));
    assert!(failed.writes.iter().any(|v| v["method"] == "session/prompt" && v["params"]["prompt"][0]["text"] == "follow-up"));
}
