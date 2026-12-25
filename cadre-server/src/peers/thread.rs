use super::*;
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use std::{collections::HashMap, convert::Infallible};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

const MAX: usize = 8 * 1024 * 1024;
fn error(reason: &str, label: Option<&str>) -> Value {
    json!({"_tag":"PeerLinkThreadReadError","reason":reason,"label":label,"message":match reason{
        "expired"|"rejected"=>"The peer no longer accepts this link.",
        "thread_not_found"=>"This thread does not exist on the linked environment.",
        "unknown_link"=>"This environment is not linked.",
        "incompatible"=>"Incompatible peer response.",
        _=>"Cannot read from the linked environment."
    }})
}
fn field<'a>(input: &'a Value, key: &str) -> Result<&'a str, Value> {
    required(input, key).map_err(|_| error("incompatible", None))
}
fn lookup<'a>(app: &App, input: &'a Value) -> Result<(Lease, &'a str), Value> {
    let lease = app
        .peers
        .lease(field(input, "environmentId")?)
        .map_err(|e| error(e["reason"].as_str().unwrap_or("unknown_link"), None))?;
    Ok((lease, field(input, "threadId")?))
}
async fn open(
    app: &App,
    entry: &Record,
    path: &str,
    query: &[(&str, &str)],
) -> Result<reqwest::Response, Value> {
    let fail = |reason| error(reason, Some(&entry.link.label));
    let base = app
        .peers
        .resolve(entry)
        .await
        .map_err(|_| fail("unreachable"))?;
    let response = tokio::time::timeout(
        Duration::from_secs(15),
        app.peers
            .http
            .get(format!("{base}/api/links/thread/{path}"))
            .query(query)
            .bearer_auth(&entry.token)
            .send(),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(|| fail("unreachable"))?;
    match response.status() {
        StatusCode::OK => Ok(response),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(fail("rejected")),
        StatusCode::NOT_FOUND => Err(fail("thread_not_found")),
        _ => Err(fail("unreachable")),
    }
}
pub(super) async fn read(app: &App, tag: &str, input: &Value) -> Result<Value, Value> {
    let (mut lease, id) = lookup(app, input)?;
    let entry = lease.entry.clone();
    let label = Some(entry.link.label.as_str());
    let (path, extra) = if tag == "peerLinks.threadItem" {
        ("item", ("item", field(input, "itemId")?))
    } else {
        ("history", ("cursor", field(input, "cursor")?))
    };
    tokio::select! {biased;
        _=lease.ended()=>Err(error("expired",label)),
        value=async{
            let response=open(app,&entry,path,&[("thread",id),extra]).await?;
            let value=tokio::time::timeout(Duration::from_secs(20),net::read(response,MAX)).await.ok().and_then(Result::ok).ok_or_else(||error("unreachable",label))?;
            let valid=if path=="item"{
                value.get("item").is_some_and(|v|v.is_null()||(v["threadId"]==id&&v["id"]==extra.1))
            }else{
                value["items"].is_array()&&value["snapshotSequence"].is_u64()&&value["hasMoreHistory"].is_boolean()
            };
            if !valid{return Err(error("incompatible",label))}
            Ok(value)
        }=>value
    }
}
type Output = Result<Value, Value>;
async fn relay(app: &App, input: &Value, tx: &mpsc::Sender<Output>) -> Result<(), Value> {
    let (mut lease, id) = lookup(app, input)?;
    let entry = lease.entry.clone();
    let fail = |reason| error(reason, Some(&entry.link.label));
    tokio::select! {biased;
        _=lease.ended()=>Err(fail("expired")),
        result=async {
            let mut response=open(app,&entry,"stream",&[("thread",id)]).await?;
            let mut line=Vec::new();
            let mut event=Vec::new();
            let mut first=true;
            loop{
                let chunk=tokio::time::timeout(Duration::from_secs(60),response.chunk()).await.ok().and_then(Result::ok).flatten().ok_or_else(||fail("unreachable"))?;
                for part in chunk.split_inclusive(|b|*b==b'\n'){
                    if line.len()+event.len()+part.len()>MAX{return Err(fail("incompatible"))}
                    line.extend_from_slice(part);
                    if !line.ends_with(b"\n"){continue}
                    line.pop();
                    if line.last()==Some(&b'\r'){line.pop();}
                    if let Some(bytes)=line.strip_prefix(b"data:"){
                        event.extend_from_slice(bytes);
                        event.push(b'\n');
                    }else if line.is_empty()&&!event.is_empty(){
                        let value:Value=serde_json::from_slice(&event).map_err(|_|fail("incompatible"))?;
                        let valid=if first{value["kind"]=="snapshot"&&value["projection"]["thread"]["id"]==id&&value["snapshotSequence"].is_u64()}
                            else{value["kind"]=="event"&&value["event"]["threadId"]==id&&value["sequence"].is_u64()};
                        if !valid || value.get("type").is_some(){return Err(fail("incompatible"))}
                        first=false;
                        if tx.send(Ok(value)).await.is_err(){return Ok(())}
                        event.clear();
                    }
                    line.clear();
                }
            }
        }=>result
    }
}
pub fn subscribe(app: App, input: Value) -> ReceiverStream<Output> {
    let (tx, rx) = mpsc::channel(8);
    tokio::spawn(async move {
        tokio::select! {
            _=tx.closed()=>{},
            result=relay(&app,&input,&tx)=>if let Err(e)=result{let _=tx.send(Err(e)).await;}
        }
    });
    ReceiverStream::new(rx)
}

type Params = Query<HashMap<String, String>>;
pub async fn history(
    State(app): State<App>,
    headers: HeaderMap,
    Query(params): Params,
) -> Response {
    let Some((_, mut revoked, ttl, _)) = auth::peer::admit(&app, &headers) else {
        return auth::invalid();
    };
    let (Some(id), Some(cursor)) = (params.get("thread").cloned(), params.get("cursor").cloned())
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(slot) = app.readers.clone().try_acquire_owned() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    tokio::select! { biased;
        _=revoked.changed()=>auth::invalid(),
        _=tokio::time::sleep(ttl)=>auth::invalid(),
        response=tokio::task::spawn_blocking(move||{let _slot=slot;app.store.bounded(id,Some(&cursor))})=>match response{
            Ok(Ok(value))=>Json(value).into_response(),
            _=>StatusCode::BAD_REQUEST.into_response()
        }
    }
}
pub async fn item(State(app): State<App>, headers: HeaderMap, Query(params): Params) -> Response {
    let Some((_, mut revoked, _, _)) = auth::peer::admit(&app, &headers) else {
        return auth::invalid();
    };
    let (Some(thread), Some(item)) = (params.get("thread").cloned(), params.get("item").cloned())
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    tokio::select! {biased;
        _=revoked.changed()=>auth::invalid(),
        result=tokio::task::spawn_blocking(move||app.store.item(&thread,&item))=>match result{
            Ok(Ok(value))=>Json(value).into_response(),
            _=>StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}
pub async fn stream(State(app): State<App>, headers: HeaderMap, Query(params): Params) -> Response {
    let Some((_, mut revoked, ttl, _)) = auth::peer::admit(&app, &headers) else {
        return auth::invalid();
    };
    let Some(thread) = params.get("thread").cloned() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(mut changes) = app.store.changes.as_ref().map(|c| c.subscribe()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let deadline = tokio::time::Instant::now() + ttl;
    let id = thread.clone();
    let Ok(Ok(mut snapshot)) =
        tokio::task::spawn_blocking(move || app.store.bounded(id, None)).await
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let sequence = snapshot["snapshotSequence"].as_u64().unwrap_or_default();
    snapshot["kind"] = json!("snapshot");
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(2);
    tokio::spawn(async move {
        let forward = async {
            let Ok(initial) = Event::default().json_data(snapshot) else {
                return;
            };
            if tx.send(Ok(initial)).await.is_err() {
                return;
            }
            while let Ok(change) = changes.recv().await {
                if change.sequence <= sequence {
                    continue;
                }
                let Some(event) = change
                    .event
                    .as_ref()
                    .filter(|event| event["threadId"] == thread)
                else {
                    continue;
                };
                let Ok(update) = Event::default()
                    .json_data(json!({"kind":"event","sequence":change.sequence,"event":event}))
                else {
                    return;
                };
                if tx.send(Ok(update)).await.is_err() {
                    return;
                }
            }
        };
        tokio::select! {biased;_=revoked.changed()=>{},_=tokio::time::sleep_until(deadline)=>{},_=tx.closed()=>{},_=forward=>{}}
    });
    Sse::new(ReceiverStream::new(rx))
        .keep_alive(KeepAlive::default())
        .into_response()
}
