//! Partial MSC4186 implementation on the deployed unstable wire format.
//! Do not advertise until client conformance is verified.
use super::*;
use std::collections::BTreeMap;

#[derive(Deserialize,Clone,Default)]
#[serde(deny_unknown_fields)]
struct Subscription { timeline_limit: u64, required_state: Vec<(String,String)> }

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    ranges: Option<Vec<[usize;2]>>,
    slow_get_all_rooms: Option<bool>,
    timeline_limit: u64,
    required_state: Vec<(String,String)>,
    filters: Option<ListFilter>,
}

#[derive(Default,Deserialize)]
#[serde(deny_unknown_fields)]
struct ListFilter {
    is_invite: Option<bool>,
    is_encrypted: Option<bool>,
    is_dm: Option<bool>,
    room_types: Option<Vec<Option<String>>>,
    not_room_types: Option<Vec<Option<String>>>,
    tags: Option<Vec<String>>,
    not_tags: Option<Vec<String>>,
    room_name_like: Option<String>,
}

impl ListFilter {
    fn matches_tags(&self,tags: Option<&serde_json::Map<String,Value>>) -> bool {
        let intersects = |wanted: &Vec<String>|tags.is_some_and(|tags|wanted.iter().any(|tag|tags.contains_key(tag)));
        self.tags.as_ref().is_none_or(intersects) && !self.not_tags.as_ref().is_some_and(intersects)
    }

    fn matches_room_type(&self,kind: Option<&str>) -> bool {
        let contains = |types: &Vec<Option<String>>|types.iter().any(|entry|entry.as_deref()==kind);
        self.room_types.as_ref().is_none_or(contains) && !self.not_room_types.as_ref().is_some_and(contains)
    }
}

#[derive(Default,Deserialize,serde::Serialize,PartialEq)]
struct Position {
    #[serde(default,skip_serializing_if="Vec::is_empty")]
    room_ids: Vec<String>,
    joined: rooms::Positions,
    #[serde(default)] room_configs: BTreeMap<String,String>,
    #[serde(default,skip_serializing_if="BTreeMap::is_empty")]
    timeline_limits: BTreeMap<String,u64>,
    #[serde(default,skip_serializing_if="BTreeMap::is_empty")]
    join_generations: BTreeMap<String,String>,
    membership: BTreeMap<String,String>,
    lists: BTreeMap<String,String>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    directory: Option<u64>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    key_inventory: Option<(usize,bool)>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    key_peers: Option<std::collections::BTreeSet<String>>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    account_data: Option<(u64,String)>,
    #[serde(default,skip_serializing_if="std::collections::BTreeSet::is_empty")]
    account_rooms: std::collections::BTreeSet<String>,
    #[serde(default,skip_serializing_if="BTreeMap::is_empty")]
    typing: typing::Snapshot,
    #[serde(default,skip_serializing_if="BTreeMap::is_empty")]
    receipts: typing::Snapshot,
    #[serde(default,skip_serializing_if="BTreeMap::is_empty")]
    direct: BTreeMap<String,bool>,
}

impl Position {
    fn map_room_ids(&mut self,convert: impl Fn(String)->String) {
        fn remap<V>(map: &mut BTreeMap<String,V>,convert: &impl Fn(String)->String) {
            *map = std::mem::take(map).into_iter().map(|(id,value)|(convert(id),value)).collect();
        }
        remap(&mut self.joined,&convert);
        remap(&mut self.room_configs,&convert);
        remap(&mut self.timeline_limits,&convert);
        remap(&mut self.join_generations,&convert);
        remap(&mut self.membership,&convert);
        remap(&mut self.direct,&convert);
        self.account_rooms = std::mem::take(&mut self.account_rooms).into_iter().map(convert).collect();
    }

    fn compact(&mut self,server: &str) {
        let suffix = format!(":{server}");
        let ids = self.joined.keys().chain(self.membership.keys()).cloned().collect::<std::collections::BTreeSet<_>>();
        let dictionary = ids.iter().enumerate().map(|(i,id)|(id.as_str(),i.to_string())).collect::<BTreeMap<_,_>>();
        self.map_room_ids(|id|dictionary.get(id.as_str()).cloned().unwrap_or(id));
        self.room_ids = ids.into_iter().map(|id|id.strip_suffix(&suffix).map(str::to_owned).unwrap_or(id)).collect();
    }

    fn expand(&mut self,server: &str) {
        let dictionary = std::mem::take(&mut self.room_ids);
        self.map_room_ids(|id| {
            let id = id.parse::<usize>().ok().and_then(|index|dictionary.get(index)).cloned().unwrap_or(id);
            if id.contains(':') {id} else {format!("{id}:{server}")}
        });
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    conn_id: Option<String>,
    room_subscriptions: Option<BTreeMap<String,Subscription>>,
    lists: Option<BTreeMap<String,List>>,
    extensions: Option<Extensions>,
}

// Ignore unsupported extensions: newer clients can request them alongside the
// subset we implement, without getting a response that claims support.
#[derive(Default,Deserialize)]
struct Extensions { to_device: Option<Inbox>, e2ee: Option<Enabled>, account_data: Option<RoomExtension>, typing: Option<RoomExtension>, receipts: Option<RoomExtension> }

#[derive(Default,Deserialize)]
struct RoomExtension {
    #[serde(default)] enabled: bool,
    lists: Option<Vec<String>>,
    rooms: Option<Vec<String>>,
}

impl RoomExtension {
    fn includes(&self,room: &str,subscriptions: &BTreeMap<String,Subscription>,windows: &BTreeMap<String,std::collections::BTreeSet<String>>) -> bool {
        (subscriptions.contains_key(room) && self.rooms.as_ref().is_none_or(|ids|ids.iter().any(|id|id==room || id=="*")))
            || windows.iter().any(|(name,ids)|ids.contains(room) && self.lists.as_ref().is_none_or(|lists|lists.iter().any(|list|list==name || list=="*")))
    }
}

#[derive(Deserialize)]
struct Enabled { #[serde(default)] enabled: bool }

#[derive(Deserialize)]
struct Inbox {
    #[serde(default)] enabled: bool,
    limit: Option<u64>,
    since: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Params { pos: Option<String>, timeout: Option<u64>, set_presence: Option<String> }

fn valid_selectors(rules: &[(String,String)]) -> bool {
    rules.len()<=64 && rules.iter().all(|(kind,key)|!kind.is_empty() && kind.len()<=255 && key.len()<=255
        && !kind.chars().any(char::is_control) && !key.chars().any(char::is_control))
}

fn selected(event: &Value,rules: &[(String,String)],own: &str,senders: &std::collections::BTreeSet<&str>) -> bool {
    let kind = event["type"].as_str().unwrap_or_default();
    let key = event["state_key"].as_str().unwrap_or_default();
    let matches_key = |k: &str| match k {
            "*" => true,
            "$ME" => key==own,
            "$LAZY" => kind=="m.room.member" && senders.contains(key),
            _ => k==key,
    };
    if rules.iter().any(|(t,k)|t=="*" && k=="*") {
        let mut overrides = rules.iter().filter(|(t,_)|t==kind).peekable();
        return overrides.peek().is_none() || overrides.any(|(_,k)|matches_key(k));
    }
    rules.iter().any(|(t,k)|(t=="*" || t==kind) && matches_key(k))
}

pub(super) async fn sync(State(app): State<Arc<App>>,headers: HeaderMap,query: std::result::Result<Query<Params>,axum::extract::rejection::QueryRejection>,
    body: std::result::Result<Json<Request>,axum::extract::rejection::JsonRejection>) -> Result<Json<Value>> {
    let session = app.auth(&headers).await?;
    if !app.experimental_rooms { return Err(Error(StatusCode::NOT_FOUND,"M_UNRECOGNIZED","Sliding sync is not enabled")); }
    let Query(query) = query.map_err(|_|invalid())?;
    let Json(body) = body.map_err(|error| {
        #[cfg(debug_assertions)]
        if std::env::var_os("MATRIX_DM_TRACE_LOCAL").is_some() {
            // Report only the deserializer path and field name, never request values.
            let message = error.body_text();
            let location = message.split_once(": ").and_then(|(_,detail)|detail.split_once(": ")).map(|(path,_)|path).unwrap_or("body");
            let unknown = message.split_once("unknown field `").and_then(|(_,rest)|rest.split_once('`')).map(|(field,_)|field);
            eprintln!("dm-local Sliding Sync request rejected at {location}; unknown_field={unknown:?}");
        }
        match error {
            axum::extract::rejection::JsonRejection::JsonSyntaxError(_) => Error(StatusCode::BAD_REQUEST,"M_BAD_JSON","Invalid sliding sync JSON"),
            _ => invalid(),
        }
    })?;
    if query.set_presence.as_deref().is_some_and(|state|!matches!(state,"online" | "offline" | "unavailable")) { return Err(invalid()); }
    let conn_id = body.conn_id.as_deref().unwrap_or_default();
    let subscriptions = body.room_subscriptions.unwrap_or_default();
    let lists = body.lists.unwrap_or_default();
    let requested_extensions = body.extensions.unwrap_or_default();
    if conn_id.len()>64 || conn_id.chars().any(char::is_control)
        || subscriptions.len()>24 || subscriptions.values().any(|r|!valid_selectors(&r.required_state))
        || lists.len()>16 || lists.iter().any(|(name,list)|name.is_empty() || name.len()>64 || name.chars().any(char::is_control) || !valid_selectors(&list.required_state)
            || list.ranges.as_ref().is_some_and(|ranges|ranges.len()>16 || ranges.iter().any(|[first,last]|first>last || last.saturating_sub(*first)>1000))) {
        return Err(invalid());
    }
    for room in subscriptions.keys() { ruma_common::RoomId::parse(room.as_str()).map_err(|_|invalid())?; }
    let scope = format!("sliding-connection:{}",digest(conn_id));
    let prior = if let Some(pos) = &query.pos {
        let (body,tag) = pos.rsplit_once('~').filter(|_|pos.len()<=12500).ok_or_else(unknown_pos)?;
        session.parse(&format!("{scope}:{body}"),tag).map_err(|_|unknown_pos())?;
        let mut position: Position = serde_json::from_slice(&B64.decode(body).map_err(|_|unknown_pos())?).map_err(|_|unknown_pos())?;
        position.expand(&app.server);
        position
    } else { Position::default() };
    let default_filter = ListFilter::default();
    let inbox = requested_extensions.to_device.as_ref().filter(|ext|ext.enabled);
    let inbox_since = inbox.and_then(|ext|ext.since.as_deref()).map(|token|session.parse("inbox",token)).transpose()?.unwrap_or(0);
    let e2ee = requested_extensions.e2ee.as_ref().is_some_and(|ext|ext.enabled);
    let own = app.user_id(&session.user);
    let deadline = tokio::time::Instant::now()+Duration::from_millis(query.timeout.unwrap_or(0).min(5000));
    let mut membership_retries = 0;
    loop {
        let mut next = Position::default();
        let mut result = serde_json::Map::new();
        let mut list_results = serde_json::Map::new();
        let mut windows = BTreeMap::new();
        let mut selected_rooms = subscriptions.clone();
        let mut list_state = BTreeMap::<String,Vec<Vec<(String,String)>>>::new();
        let data = account_data::snapshot(&app,&session.user).await?;
        let direct = data.direct_rooms();
        let fixture = app.room_id();
        let mut candidates = Vec::new();
        let mut invite_previews = BTreeMap::new();
        let member_rooms = rooms::membership_positions(&app,&session.user).await?;
        for (id,status,_) in &member_rooms {
            if status=="join" {
                if lists.is_empty() && !selected_rooms.contains_key(id.as_str()) { continue; }
                if let Some(activity) = activity(&app,&session,id.as_str()).await? { candidates.push((activity,id.to_string(),false,true)); }
            } else if status=="invite" {
                if lists.is_empty() && !selected_rooms.contains_key(id.as_str()) { continue; }
                if let Some((event,ts,preview)) = rooms::sliding_membership(&app,id,&session.user,status).await? {
                    if !preview["invite_state"].as_array().is_some_and(|state|data.allows_invite(state)) { continue; }
                    candidates.push((ts,id.to_string(),true,true));
                    invite_previews.insert(id.as_str(),(event,ts,preview));
                }
            }
        }
        if app.fixture_member(&session.user) && (!lists.is_empty() || selected_rooms.contains_key(&fixture)) {
            if let Some(activity) = activity(&app,&session,&fixture).await? { candidates.push((activity,fixture.clone(),false,app.encrypted)); }
        }
        candidates.sort_by(|a,b|b.0.cmp(&a.0).then_with(||a.1.cmp(&b.1)));
        let mut names = BTreeMap::new();
        if lists.values().any(|list|list.filters.as_ref().is_some_and(|filter|filter.room_name_like.is_some())) {
            for (_,id,invited,_) in &candidates {
                let name = if *invited {
                    invite_previews.get(id.as_str()).and_then(|(_,_,preview)|preview["invite_state"].as_array())
                        .and_then(|state|state.iter().find(|event|event["type"]=="m.room.name"))
                        .and_then(|event|event["content"]["name"].as_str()).filter(|name|!name.is_empty()).map(str::to_owned)
                } else if id==&fixture { Some("Alice & Bob (test only)".to_owned()) }
                    else { rooms::room_name(&app,&ruma_common::RoomId::parse(id.as_str()).map_err(|_|unavailable())?).await? };
                if let Some(name) = name { names.insert(id.as_str(),name.to_lowercase()); }
            }
        }
        for (name,list) in &lists {
            let filter = list.filters.as_ref().unwrap_or(&default_filter);
            let search = filter.room_name_like.as_ref().map(|name|name.to_lowercase());
            let matching = candidates.iter().filter(|(_,id,invite,encrypted)|filter.is_invite.is_none_or(|wanted|wanted==*invite)
                && filter.is_encrypted.is_none_or(|wanted|wanted==*encrypted)
                // Every room in the current local engine is an untyped chat room.
                && filter.matches_room_type(None)
                && filter.matches_tags(data.tags(id))
                && search.as_ref().is_none_or(|needle|names.get(id.as_str()).is_some_and(|name|name.contains(needle)))
                && filter.is_dm.is_none_or(|wanted|wanted==direct.contains(id.as_str()))).collect::<Vec<_>>();
            let all = [[0,matching.len().saturating_sub(1)]];
            let ranges = if list.slow_get_all_rooms==Some(true) { &all[..] } else {list.ranges.as_deref().unwrap_or(&all)};
            let mut ops = Vec::new();
            let mut configured = std::collections::BTreeSet::new();
            for &[first,last] in ranges {
                if first>=matching.len() { continue; }
                let last = last.min(matching.len()-1);
                let ids = matching[first..=last].iter().map(|(_,id,_,_)|id).collect::<Vec<_>>();
                for id in &ids {
                    if !configured.insert(*id) { continue; }
                    let sub = selected_rooms.entry((*id).clone()).or_default();
                    sub.timeline_limit = sub.timeline_limit.max(list.timeline_limit);
                    list_state.entry((*id).clone()).or_default().push(list.required_state.clone());
                }
                ops.push(json!({"op":"SYNC","range":[first,last],"room_ids":ids}));
            }
            let mut response = json!({"count":matching.len(),"ops":ops});
            let version = typing::marker(&response.to_string());
            if prior.lists.get(name)==Some(&version) { response["ops"] = json!([]); }
            else if prior.lists.contains_key(name) {
                let ops = response["ops"].as_array_mut().ok_or_else(unavailable)?;
                for &[first,last] in ranges {
                    let tail = matching.len().max(first);
                    if tail<=last { ops.push(json!({"op":"INVALIDATE","range":[tail,last]})); }
                }
            }
            next.lists.insert(name.clone(),version);
            list_results.insert(name.clone(),response);
            windows.insert(name.clone(),configured.into_iter().cloned().collect());
        }
        for (room,sub) in &mut selected_rooms {
            sub.timeline_limit = sub.timeline_limit.min(50);
            let mut selectors = list_state.remove(room).unwrap_or_default();
            if !sub.required_state.is_empty() { selectors.push(std::mem::take(&mut sub.required_state)); }
            for rules in &mut selectors { rules.sort_unstable(); rules.dedup(); }
            selectors.sort_unstable();
            selectors.dedup();
            let Some((activity,_,_,_)) = candidates.iter().find(|(_,id,invite,_)|id==room && !invite) else { continue; };
            let (partition,experimental) = match rooms::authorized_partition(&app,&session,room).await {
                Ok(value) => value,
                Err(Error(StatusCode::FORBIDDEN,_,_)) => continue,
                Err(error) => return Err(error),
            };
            let head = app.head(&partition).await?;
            let config = typing::marker(&serde_json::to_string(&(sub.timeline_limit,&selectors)).map_err(|_|unavailable())?);
            let generation = member_rooms.iter().find(|(id,status,_)|id.as_str()==room && status=="join")
                .and_then(|(_,_,id)|id.as_deref()).map(typing::marker);
            let previous = prior.joined.get(room).copied().filter(|_|prior.join_generations.get(room)==generation.as_ref());
            if let Some(generation) = generation { next.join_generations.insert(room.clone(),generation); }
            let reconfigured = prior.room_configs.get(room)!=Some(&config);
            if previous.is_some_and(|seq|seq>head) { return Err(unknown_pos()); }
            let since = previous.filter(|_|!reconfigured);
            next.room_configs.insert(room.clone(),config);
            next.timeline_limits.insert(room.clone(),sub.timeline_limit);
            next.joined.insert(room.clone(),head);
            let is_dm = direct.contains(room.as_str());
            next.direct.insert(room.clone(),is_dm);
            if since==Some(head) {
                if prior.direct.get(room)!=Some(&is_dm) { result.insert(room.clone(),json!({"is_dm":is_dm})); }
                continue;
            }
            // For a changed projection, send a replacement snapshot, including
            // older events if the client expanded its requested timeline.
            let start = since.unwrap_or(0).max(head.saturating_sub(sub.timeline_limit.min(50)));
            let mut num_live = 0;
            let mut timeline = app.events(&partition,start,head,&session).await?.into_iter().enumerate().filter_map(|(offset,event)| {
                if !data.allows_timeline_event(&event) { return None; }
                if previous.is_some_and(|seq|start+offset as u64+1>seq) { num_live += 1; }
                Some(event)
            }).collect::<Vec<_>>();
            if experimental && start>since.unwrap_or(0) { bundle_page(&app,&session,&partition,None,head,&mut timeline).await?; }
            let room_id = ruma_common::RoomId::parse(room.as_str()).map_err(|_|invalid())?;
            let indexed = experimental && rooms::has_state_history(&app,&partition).await?;
            let (versions,state): (Vec<_>,Vec<_>) = if indexed {
                rooms::versioned_state_at(&app,&room_id,head).await?.into_iter().unzip()
            } else {
                // Older local rooms have current state but no complete historical
                // index. Repeat their selected state rather than invent a delta.
                let state = if experimental { rooms::legacy_state(&app,&room_id).await? } else { room_state(&app) };
                (vec![if experimental {head} else {0};state.len()],state)
            };
            let summary = rooms::summary(&state,&own);
            let heroes = summary["m.heroes"].as_array().map(|ids|ids.iter().filter_map(|id| {
                let member = state.iter().find(|event|event["type"]=="m.room.member" && &event["state_key"]==id)?;
                let mut hero = json!({"user_id":id});
                if let Some(name) = member["content"]["displayname"].as_str() { hero["display_name"] = json!(name); }
                if let Some(avatar) = member["content"]["avatar_url"].as_str() { hero["avatar_url"] = json!(avatar); }
                Some(hero)
            }).collect::<Vec<_>>());
            let name = state.iter().find(|e|e["type"]=="m.room.name").and_then(|e|e["content"]["name"].as_str()).filter(|name|!name.is_empty()).map(str::to_owned);
            let avatar = state.iter().find(|e|e["type"]=="m.room.avatar").and_then(|e|e["content"]["url"].as_str()).map(str::to_owned);
            let senders = timeline.iter().filter_map(|event|event["sender"].as_str()).collect::<std::collections::BTreeSet<_>>();
            let state = state.into_iter().zip(versions).filter_map(|(event,version)| {
                let lazy_needed = event["type"]=="m.room.member"
                    && event["state_key"].as_str().is_some_and(|user|senders.contains(user))
                    && selectors.iter().flatten().any(|(kind,key)|(kind=="m.room.member" || kind=="*") && key=="$LAZY");
                let fresh = since.is_none_or(|since|version>since) || lazy_needed;
                (fresh && selectors.iter().any(|rules|selected(&event,rules,&own,&senders))).then_some(event)
            }).collect::<Vec<_>>();
            match rooms::authorized_partition(&app,&session,room).await {
                Ok(_) => {},
                Err(Error(StatusCode::FORBIDDEN,_,_)) => { next.joined.remove(room); next.room_configs.remove(room); next.timeline_limits.remove(room); next.join_generations.remove(room); next.direct.remove(room); continue; },
                Err(error) => return Err(error),
            }
            let scope = if experimental {format!("back:{room}")} else {"back".into()};
            let mut payload = json!({"membership":"join","is_dm":is_dm,"bump_stamp":activity,"initial":since.is_none(),"name":name,"avatar":avatar,"joined_count":summary["m.joined_member_count"],
                "invited_count":summary["m.invited_member_count"],"required_state":state,"timeline":timeline,"limited":start>since.unwrap_or(0),
                "prev_batch":session.cursor(&scope,start),"num_live":num_live});
            if let Some(heroes) = heroes { payload["heroes"] = json!(heroes); }
            if previous.is_some_and(|seq|start<seq) && prior.timeline_limits.get(room).is_some_and(|n|*n<sub.timeline_limit) {
                payload["expanded_timeline"] = json!(true);
            }
            result.insert(room.clone(),payload);
        }
        for (id,status,_) in &member_rooms {
            let room = id.as_str();
            if !(status=="invite" && selected_rooms.contains_key(room)
                || matches!(status.as_str(),"leave" | "ban") && (prior.joined.contains_key(room) || prior.membership.contains_key(room))) { continue; }
            let membership = if status=="invite" { invite_previews.remove(room) }
                else { rooms::sliding_membership(&app,id,&session.user,status).await? };
            if let Some((event_id,ts,mut event)) = membership {
                let version = typing::marker(&event_id);
                if prior.membership.get(room)!=Some(&version) {
                    event["bump_stamp"] = json!(ts);
                    result.insert(room.to_owned(),event);
                }
                next.membership.insert(room.to_owned(),version);
            }
        }
        // Revalidate even rooms whose timeline did not change before reading
        // their scoped extensions (notably typing and other users' receipts).
        let mut revoked = Vec::new();
        for room in next.joined.keys() {
            match rooms::authorized_partition(&app,&session,room).await {
                Ok(_) => {},
                Err(Error(StatusCode::FORBIDDEN,_,_)) => revoked.push(room.clone()),
                Err(error) => return Err(error),
            }
        }
        for room in revoked {
            next.joined.remove(&room);
            next.room_configs.remove(&room);
            next.timeline_limits.remove(&room);
            next.join_generations.remove(&room);
            next.direct.remove(&room);
            result.remove(&room);
        }
        let mut extensions = serde_json::Map::new();
        let mut inbox_ready = false;
        if let Some(inbox) = inbox {
            let head = to_device::head(&app,&session).await?;
            let (end,events) = to_device::batch_with_limit(&app,&session,inbox_since,head,inbox.limit.unwrap_or(32)).await?;
            inbox_ready = !events.is_empty();
            extensions.insert("to_device".into(),json!({"next_batch":session.cursor("inbox",end),"events":events}));
        }
        if e2ee {
            let directory = device_keys::head(&app).await?;
            let (count,fallback) = device_keys::counts(&app,&session).await?;
            next.key_inventory = Some((count,!fallback.is_empty()));
            let mut payload = json!({"device_one_time_keys_count":{"signed_curve25519":count},"device_unused_fallback_key_types":fallback});
            // Inspect all shared rooms, not only the current list windows. The
            // directory generation detects key changes; the peer set detects
            // users no longer sharing any room with this session's account.
            // An operator can suspend a roster entry without writing the
            // device directory, so the peer set must be checked independently.
            let peers = rooms::key_peers(&app,&session.user).await?;
            let directory_changed = prior.directory!=Some(directory);
            let left = prior.key_peers.iter().flatten().filter(|user|!peers.contains(*user))
                .map(|user|app.user_id(user)).collect::<Vec<_>>();
            let changed = peers.iter().filter(|user|directory_changed || prior.key_peers.as_ref().is_some_and(|old|!old.contains(*user)))
                .map(|user|app.user_id(user)).collect::<Vec<_>>();
            if !changed.is_empty() || !left.is_empty() { payload["device_lists"] = json!({"changed":changed,"left":left}); }
            // Keep cursor size bounded for very large shared subsets. Until
            // a server-side change log exists, only small peer sets track left.
            if serde_json::to_vec(&peers).map_err(|_|unavailable())?.len()<=1024 { next.key_peers = Some(peers); }
            next.directory = Some(directory);
            extensions.insert("e2ee".into(),payload);
        }
        if let Some(ext) = requested_extensions.account_data.as_ref().filter(|ext|ext.enabled) {
            let covered = next.joined.keys().filter(|id|ext.includes(id,&subscriptions,&windows)).collect::<Vec<_>>();
            let scope = typing::marker(&serde_json::to_string(&covered).map_err(|_|unavailable())?);
            let since = prior.account_data.as_ref().map_or(0,|(seq,_)|*seq);
            let same_scope = prior.account_data.as_ref().is_some_and(|(_,old)|old==&scope);
            let mut global = json!({"events":data.global_events(since)});
            if prior.account_data.is_none() { add_default_push_rules(&app,&session,&mut global)?; }
            let mut per_room = serde_json::Map::new();
            for room in covered {
                let from = if same_scope || prior.account_rooms.contains(room) {since} else {0};
                next.account_rooms.insert(room.clone());
                let events = data.room_events(room,from);
                if !events.is_empty() { per_room.insert(room.clone(),json!(events)); }
            }
            next.account_data = Some((data.seq,scope));
            extensions.insert("account_data".into(),json!({"global":global["events"],"rooms":per_room}));
        }
        if let Some(ext) = requested_extensions.typing.as_ref().filter(|ext|ext.enabled) {
            let mut per_room = serde_json::Map::new();
            for room in next.joined.keys().filter(|id|ext.includes(id,&subscriptions,&windows)) {
                if let Some(event) = typing::room_event(&app,room,&prior.typing,&mut next.typing).await? {
                    per_room.insert(room.clone(),event);
                }
            }
            extensions.insert("typing".into(),json!({"rooms":per_room}));
        }
        let receipt_ext = requested_extensions.receipts.as_ref().filter(|ext|ext.enabled);
        let account_ext = requested_extensions.account_data.as_ref().filter(|ext|ext.enabled);
        let mut room_receipts = serde_json::Map::new();
        for room in next.joined.keys() {
            let included = |ext: &RoomExtension| ext.includes(room,&subscriptions,&windows);
            let deliver_receipt = receipt_ext.is_some_and(included);
            let deliver_marker = account_ext.is_some_and(included);
            if !deliver_receipt && !deliver_marker { continue; }
            // The Sliding Sync extension has one receipt event per room.
            let (receipts,marker) = receipts::room_events(&app,&session,room,&prior.receipts,&mut next.receipts,deliver_receipt,deliver_marker,false).await?;
            if let Some(event) = receipts.into_iter().next() { room_receipts.insert(room.clone(),event); }
            if let Some(event) = marker {
                let events = &mut extensions.get_mut("account_data").ok_or_else(unavailable)?["rooms"][room];
                if events.is_null() { *events = json!([]); }
                events.as_array_mut().ok_or_else(unavailable)?.push(event);
            }
        }
        if receipt_ext.is_some() { extensions.insert("receipts".into(),json!({"rooms":room_receipts})); }
        // Lists and scoped extensions must agree with the same membership
        // snapshot. Discard the whole projection if a join, kick or invitation
        // raced with the reads rather than signing a partially visible result.
        if member_rooms!=rooms::membership_positions(&app,&session.user).await? {
            membership_retries += 1;
            if membership_retries>=3 { return Err(unavailable()); }
            continue;
        }
        app.auth(&headers).await?;
        let now = tokio::time::Instant::now();
        if query.pos.is_none() || next!=prior || inbox_ready || now>=deadline {
            next.compact(&app.server);
            let body = B64.encode(serde_json::to_vec(&next).map_err(|_|unavailable())?);
            let tag = session.cursor(&format!("{scope}:{body}"),0);
            return Ok(Json(json!({"pos":format!("{body}~{tag}"),"rooms":result,"lists":list_results,"extensions":extensions})));
        }
        tokio::time::sleep_until((now+Duration::from_millis(750)).min(deadline)).await;
    }
}

async fn activity(app: &App,session: &Session,room: &str) -> Result<Option<u64>> {
    let (partition,experimental) = match rooms::authorized_partition(app,session,room).await {
        Ok(value) => value,
        Err(Error(StatusCode::FORBIDDEN,_,_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    if let Some(stamp) = app.read(&partition,"head").await?.as_ref().and_then(|row|integer(row,"bump_stamp")) {
        return Ok(Some(stamp));
    }
    // Rooms without a recorded message bump use their creation time. Older
    // rooms acquire a bump with their first message after this rollout.
    if !experimental { return Ok(Some(0)); }
    let id = ruma_common::RoomId::parse(room).map_err(|_|invalid())?;
    Ok(Some(rooms::created_at(app,&id).await?))
}

fn unknown_pos() -> Error { Error(StatusCode::BAD_REQUEST,"M_UNKNOWN_POS","Unknown sliding sync position") }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_selectors_do_not_promote_list_rooms_to_subscriptions() {
        let room = "!list:local";
        let mut subscriptions = BTreeMap::new();
        let windows = BTreeMap::from([("home".into(),std::collections::BTreeSet::from([room.into()]))]);
        let explicit = RoomExtension { enabled:true,lists:Some(vec![]),rooms:Some(vec![room.into()]) };
        assert!(!explicit.includes(room,&subscriptions,&windows));
        subscriptions.insert(room.into(),Subscription::default());
        assert!(explicit.includes(room,&subscriptions,&windows));
        let through_list = RoomExtension { enabled:true,lists:Some(vec!["home".into()]),rooms:Some(vec![]) };
        assert!(through_list.includes(room,&BTreeMap::new(),&windows));
    }

    #[test]
    fn compact_position_round_trips_full_room_roster() {
        let server = format!("{}.example.org","a".repeat(60));
        let mut pos = Position::default();
        for seq in 0..=24 {
            let room = format!("!{}-{seq}:{server}","a".repeat(43));
            pos.joined.insert(room.clone(),seq as u64);
            pos.direct.insert(room.clone(),true);
            pos.room_configs.insert(room.clone(),"c".repeat(22));
            pos.timeline_limits.insert(room.clone(),50);
            pos.join_generations.insert(room.clone(),"g".repeat(22));
            pos.typing.insert(typing::marker(&room),"t".repeat(22));
            for kind in ["receipt","marker"] { pos.receipts.insert(typing::marker(&format!("{kind}:{room}")),"r".repeat(22)); }
        }
        for n in 0..16 { pos.lists.insert(format!("{n:02}{}","l".repeat(62)),"s".repeat(22)); }
        let expected = serde_json::to_vec(&pos).unwrap();
        pos.compact(&server);
        let wire = B64.encode(serde_json::to_vec(&pos).unwrap());
        assert!(wire.len()+50<=12500);
        let mut decoded: Position = serde_json::from_slice(&B64.decode(wire).unwrap()).unwrap();
        decoded.expand(&server);
        assert_eq!(serde_json::to_vec(&decoded).unwrap(),expected);
    }

    #[test]
    fn wildcard_state_keeps_only_requested_members() {
        let rules = [("*".into(),"*".into()),("m.room.member".into(),"$LAZY".into()),("m.room.member".into(),"$ME".into())];
        let own = "@me:local";
        let senders = std::collections::BTreeSet::from(["@sender:local"]);
        for user in [own,"@sender:local"] { assert!(selected(&json!({"type":"m.room.member","state_key":user}),&rules,own,&senders)); }
        assert!(!selected(&json!({"type":"m.room.member","state_key":"@other:local"}),&rules,own,&senders));
        assert!(selected(&json!({"type":"m.room.name","state_key":""}),&rules,own,&senders));
    }
}
