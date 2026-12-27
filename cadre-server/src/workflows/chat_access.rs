use super::*;
use tokio::sync::oneshot;

#[derive(Clone)]
pub(crate) struct ChatAccess {
    pub(super) run: String,
    pub(super) message: String,
    pub(super) profile: Value,
    pub(crate) disabled: Vec<String>,
}

impl ChatAccess {
    fn validate(&self, db: &Connection) -> Result<Value> {
        let state = engine::load(db, &self.run)?;
        ensure!(
            state["automaticTools"] == true
                && state["run"]["status"] == "running"
                && state["steps"].as_array().is_some_and(|steps| steps
                    .iter()
                    .any(|s| s["messageId"] == self.message && s["status"] == "running")),
            "Agent is no longer active"
        );
        let (_, version) = access::profile(db, required(&self.profile, "name")?, "")?;
        ensure!(self.profile["version"] == version, "Agent settings changed");
        Ok(state)
    }

    pub(crate) async fn check(&self, app: &App) -> Result<()> {
        let (app, scope) = (app.clone(), self.clone());
        tokio::task::spawn_blocking(move || scope.validate(&*app.store.connection()?).map(drop))
            .await?
    }

    async fn notice(
        &self,
        app: &App,
        request: Option<Value>,
        answer: Option<oneshot::Sender<bool>>,
    ) -> Result<()> {
        let (app, scope) = (app.clone(), self.clone());
        tokio::task::spawn_blocking(move ||{
            let mut streams=app.workflows.lock()?;
            let db=app.store.connection()?;
            let mut state=scope.validate(&db)?;
            let name=format!("mcp:{}",scope.message);
            let step=state["steps"].as_array().unwrap().iter().find(|s|s["messageId"]==scope.message).context("Missing agent")?["name"].clone();
            let questions=state["questions"].as_array_mut().context("Missing questions")?;
            questions.retain(|q|q["name"]!=name);
            if let Some(mut request)=request{
                request["agent"]=step;
                let kind=if answer.is_some(){"mcp-approval"}else{"mcp-sign-in"};
                questions.push(json!({"name":name,"kind":kind,"runId":scope.run,"askedAt":now(),"thread":null,"request":request}));
            }
            streams.replies.get_mut(&scope.message).context("Turn closed")?.approval=answer;
            engine::save(&db,&mut state)?;
            streams.changed(&db)
        }).await?
    }

    pub(crate) async fn sign_in(&self, app: &App, connector: Option<(&str, &str)>) -> Result<()> {
        self.notice(
            app,
            connector.map(|(server, title)| json!({"server":server,"title":title,"choices":[]})),
            None,
        )
        .await
    }

    pub(crate) async fn approve(
        &self,
        app: &App,
        server: &str,
        title: &str,
        tool: &str,
        args: &Value,
    ) -> Result<bool> {
        let (tx, rx) = oneshot::channel();
        let request = json!({"title":format!("{title} · {tool}"),"server":server,"choices":["Allow once","Decline"],"data":{"body":serde_json::to_string_pretty(args)?}});
        self.notice(app, Some(request), Some(tx)).await?;
        Ok(rx.await?)
    }
}
