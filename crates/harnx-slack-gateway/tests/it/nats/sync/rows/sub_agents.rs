// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rows of sub-agents.

use super::*;

/// The settings of a sub-agent that can call the slow tool.
const CODER: &str = "use_tools: fixture_slow_tool\n";

const LINK: &str = "https://harnx.example/agents/coder%40shared/sessions/child-1";

impl World {
    /// A turn whose sub-agent waits for the slow tool.
    async fn delegated_turn(&self) -> ThreadRecord {
        let session = self.followed_session("helper", "session-1").await;
        self.open_session("coder", "child-1").await;
        let arguments = json!({ "message": "private words", "session_id": "child-1" });
        let delegating = Answer::whole("").with_call("coder_session_prompt", arguments);
        self.model.plan(delegating);
        self.model.plan(slow("", "dishes"));
        self.model.plan(Answer::whole("a private answer"));
        session
    }

    fn row_of_the_sub_agent(&self) -> Option<FakeRow> {
        let mut rows = self.rows().concat().into_iter();
        rows.find(|row| row.id.starts_with("agent:"))
    }

    async fn wait_for_sub_agent(&self, status: &str) -> FakeRow {
        until("the sub-agent has a row", async || {
            let row = self.row_of_the_sub_agent();
            row.is_some_and(|row| row.status == status)
        })
        .await;
        self.row_of_the_sub_agent().unwrap()
    }

    fn assert_is_done(&self) {
        let rows = self.rows().concat();
        let agents = rows.iter().filter(|row| row.id.starts_with("agent:"));
        assert_eq!(agents.count(), 1, "{rows:#?}");
        let row = self.row_of_the_sub_agent().unwrap();
        assert_eq!((row.title.as_str(), row.status.as_str()), ("coder", DONE));
        assert!(row.details.starts_with("done"), "{}", row.details);
        assert!(row.details.ends_with("1 tool call"), "{}", row.details);
        assert_eq!(row.links, [LINK]);
        assert!(!self.all_calls().contains("a private answer"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sub_agent_has_a_row_with_a_link() {
    let Some(world) = World::with_tools(HELPER, CODER).await else {
        return;
    };
    let session = world.delegated_turn().await;
    let _replica = world.replica().await;
    world.prompt(&session, "go").await;
    let running = world.wait_for_sub_agent(RUNNING).await;
    assert_eq!(
        (running.title.as_str(), &running.links[..]),
        ("coder", &[LINK.to_owned()][..])
    );
    assert_eq!(running.details, "");
    world.tools.go();
    world.wait_for_answers(&[&answered("go", "Done.")]).await;
    world.wait_until_done().await;
    world.assert_is_done();
}

/// Its end comes live while nobody follows the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_row_of_a_sub_agent_is_settled_by_its_result() {
    let Some(world) = World::with_tools(HELPER, CODER).await else {
        return;
    };
    let session = world.delegated_turn().await;
    let replica = world.replica().await;
    world.prompt(&session, "go").await;
    world.wait_for_sub_agent(RUNNING).await;
    until("the row is saved", async || {
        let message = world.record().await.message;
        let mut rows = message.into_iter().flat_map(|message| message.rows);
        rows.any(|row| row.id.starts_with("agent:"))
    })
    .await;
    replica.kill();
    until("it is dead", async || {
        !world.is_followed(&session.storage_key).await
    })
    .await;
    world.tools.go();
    world.wait_for_turn(&session, 1).await;
    assert_eq!(world.row_of_the_sub_agent().unwrap().status, RUNNING);

    let _next = world.replica().await;
    world.notify(&session.storage_key).await;
    world.wait_for_answers(&[&answered("go", "Done.")]).await;
    world.wait_until_done().await;
    world.assert_is_done();
}
