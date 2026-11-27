//! First MSC4186 slice: fixed subscriptions to joined local rooms on the
//! deployed unstable wire format. Do not advertise until lists, membership
//! transitions, changing subscriptions and E2EE extensions are implemented.
use super::*;
use std::collections::BTreeMap;

#[derive(Deserialize,serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Subscription { timeline_limit: u64, required_state: Vec<(String,String)> }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    #[serde(default)] conn_id: String,
    #[serde(default)] room_subscriptions: BTreeMap<String,Subscription>,
}

#[derive(Deserialize)]
pub(super) struct Params { pos: Option<String>, timeout: Option<u64> }

fn selected(event: &Value,rules: &[(String,String)],own: &str,senders: &std::collections::BTreeSet<&str>) -> bool {
    let kind = event["type"].as_str().unwrap_or_default();
    let key = event["state_key"].as_str().unwrap_or_default();
    rules.iter().any(|(t,k)| {
        (t=="*" || t==kind) && match k.as_str() {
            "*" => true,
            "$ME" => key==own,
            "$LAZY" => kind=="m.room.member" && senders.contains(key),
            _ => k==key,
        }
    })
}

pub(super) async fn sync(State(app): State<Arc<App>>,headers: HeaderMap,Query(query): Query<Params>,Json(body): Json<Request>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    if !app.experimental_rooms { return Err(Error(StatusCode::NOT_FOUND,"M_UNRECOGNIZED","Sliding sync is not enabled")); }
    if body.conn_id.len()>64 || body.room_subscriptions.len()>24 || body.room_subscriptions.values().any(|r|r.required_state.len()>64) {
        return Err(invalid());
    }
    for room in body.room_subscriptions.keys() { ruma_common::RoomId::parse(room.as_str()).map_err(|_|invalid())?; }
    let config = serde_json::to_string(&(body.conn_id,&body.room_subscriptions)).map_err(|_|unavailable())?;
    let scope = format!("sliding:{}",digest(&config));
    let prior = if let Some(pos) = &query.pos {
        let (body,tag) = pos.rsplit_once('~').filter(|_|pos.len()<=12500).ok_or_else(unknown_pos)?;
        session.parse(&format!("{scope}:{body}"),tag).map_err(|_|unknown_pos())?;
        rooms::decode(&session,Some(body)).map_err(|_|unknown_pos())?
    } else { rooms::Positions::new() };
    let own = app.user_id(&session.user);
    let deadline = tokio::time::Instant::now()+Duration::from_millis(query.timeout.unwrap_or(0).min(5000));
    loop {
        let mut next = rooms::Positions::new();
        let mut result = serde_json::Map::new();
        let joined = rooms::list(&app,&session.user).await?;
        for (room,sub) in &body.room_subscriptions {
            if !(member(&session.user) && room.as_str()==app.room_id())
                && !joined.iter().any(|(id,membership)|id.as_str()==room && membership=="join") { continue; }
            let (partition,experimental) = match rooms::authorized_partition(&app,&session,room).await {
                Ok(value) => value,
                Err(Error(StatusCode::FORBIDDEN,_,_)) => continue,
                Err(error) => return Err(error),
            };
            let head = app.head(&partition).await?;
            let since = prior.get(room).copied();
            if since.is_some_and(|seq|seq>head) { return Err(unknown_pos()); }
            next.insert(room.clone(),head);
            if since==Some(head) { continue; }
            let start = since.unwrap_or(0).max(head.saturating_sub(sub.timeline_limit.min(50)));
            let timeline = app.events(&partition,start,head,&session).await?;
            let mut state = if experimental {
                let id = ruma_common::RoomId::parse(room.as_str()).map_err(|_|invalid())?;
                rooms::state_at(&app,&id,head).await?
            } else { room_state(&app) };
            let joined_count = state.iter().filter(|e|e["type"]=="m.room.member" && e["content"]["membership"]=="join").count();
            let invited_count = state.iter().filter(|e|e["type"]=="m.room.member" && e["content"]["membership"]=="invite").count();
            let name = state.iter().find(|e|e["type"]=="m.room.name").and_then(|e|e["content"]["name"].as_str()).filter(|name|!name.is_empty()).map(str::to_owned);
            let avatar = state.iter().find(|e|e["type"]=="m.room.avatar").and_then(|e|e["content"]["url"].as_str()).map(str::to_owned);
            let senders = timeline.iter().filter_map(|event|event["sender"].as_str()).collect();
            state.retain(|event|selected(event,&sub.required_state,&own,&senders));
            match rooms::authorized_partition(&app,&session,room).await {
                Ok(_) => {},
                Err(Error(StatusCode::FORBIDDEN,_,_)) => { next.remove(room); continue; },
                Err(error) => return Err(error),
            }
            let scope = if experimental {format!("back:{room}")} else {"back".into()};
            result.insert(room.clone(),json!({"initial":since.is_none(),"name":name,"avatar":avatar,"joined_count":joined_count,
                "invited_count":invited_count,"required_state":state,"timeline":timeline,"limited":start>since.unwrap_or(0),
                "prev_batch":session.cursor(&scope,start),"num_live":if since.is_some() {head-start} else {0}}));
        }
        app.auth(&headers).await?;
        let now = tokio::time::Instant::now();
        if query.pos.is_none() || next!=prior || now>=deadline {
            let body = rooms::encode(&session,&next)?;
            let tag = session.cursor(&format!("{scope}:{body}"),0);
            return Ok(Json(json!({"pos":format!("{body}~{tag}"),"rooms":result})));
        }
        tokio::time::sleep_until((now+Duration::from_millis(750)).min(deadline)).await;
    }
}

fn unknown_pos() -> Error { Error(StatusCode::BAD_REQUEST,"M_UNKNOWN_POS","Unknown sliding sync position") }
