//! What sits on top of playback: loudness gain, SponsorBlock, sleep timer, Discord, `follow`,
//! Last.fm sign-in, batch list actions, undo, the audio/video switch and the extra CLI verbs.

use super::*;
use crate::settings::NormalizeMode;

/// Every track of a playlist, album or mix (up to 2000), for "play next" / "add to queue".
async fn list_tracks(q: &RustyPipeQuery, id: &str, album: bool) -> Result<Vec<TrackItem>, Error> {
    if album {
        let mut a = q.music_album(id).await?;
        for t in a.tracks.iter_mut().filter(|t| t.cover.is_empty()) {
            t.cover = a.cover.clone();
        }
        return Ok(a.tracks);
    }
    if id.starts_with("RD") {
        return Ok(q.music_radio(id).await?.items);
    }
    // The raw page first (see App::open_list).
    let mut all = vec![];
    let raw = rawlist::load(q, id, 2000, |_, t| {
        all.extend(t);
        true
    })
    .await;
    if !all.is_empty() {
        return Ok(all);
    }
    let mut pl = q.music_playlist(id).await.map_err(|e| raw.err().unwrap_or(e))?;
    pl.tracks.extend_limit(q, 2000).await?;
    Ok(pl.tracks.items)
}

impl App {
    // ---- loudness, SponsorBlock, sleep timer ----

    /// `volume-gain` offset (dB) for a track, from YouTube's loudness metadata.
    pub(crate) fn gain_for(&self, id: &str) -> f64 {
        let db = self.track_loudness.get(id).copied().flatten().or_else(|| self.prefetch.as_ref().and_then(|p| p.get_loudness(id)));
        audio::loudness_gain_db(db, self.s.normalize_mode)
    }

    /// Runs every tick, before the crossfade (which fades around `base_gain_db`).
    pub(crate) fn tick_extras(&mut self) {
        let id = self.current().map(|t| t.id.clone());

        // Loudness: look the playing track's level up once, then keep mpv's gain on it.
        if self.s.normalize_mode == NormalizeMode::LoudnessDb
            && let Some(id) = &id
            && !self.track_loudness.contains_key(id)
        {
            if self.track_loudness.len() > 2000 {
                self.track_loudness.clear();
            }
            let known = self.prefetch.as_ref().and_then(|p| p.get_loudness(id));
            self.track_loudness.insert(id.clone(), known);
            if known.is_none() {
                let (tx, waker, id) = (self.tx.clone(), self.waker.clone(), id.clone());
                std::thread::spawn(move || {
                    let db = audio::fetch_loudness_db(&id);
                    tx.send(Msg::Loudness(id, db)).ok();
                    waker.wake();
                });
            }
        }
        self.base_gain_db = id.as_deref().map_or(0.0, |i| self.gain_for(i));
        // While fading, the crossfade owns the gain.
        if !self.fader.as_ref().is_some_and(|f| f.active()) {
            let now: f64 = self.mpv.get_property("volume-gain").unwrap_or(0.0);
            if (now - self.base_gain_db).abs() > 0.01 {
                self.mpv.set_property("volume-gain", self.base_gain_db).ok();
            }
        }

        // SponsorBlock: non-music parts of a video are skipped once each.
        if self.s.sponsorblock
            && let Some(id) = &id
        {
            if self.sponsor.as_ref().is_none_or(|(sid, _)| sid != id) {
                self.sponsor = Some((id.clone(), vec![]));
                let (tx, waker, id) = (self.tx.clone(), self.waker.clone(), id.clone());
                std::thread::spawn(move || {
                    let segs = sponsor::fetch(&id);
                    tx.send(Msg::Sponsor(id, segs)).ok();
                    waker.wake();
                });
            }
            let t = self.pl.time;
            let hit = self.sponsor.as_ref().and_then(|(_, segs)| segs.iter().find(|s| t >= s.start && t < s.end - 0.3).cloned());
            if let Some(seg) = hit {
                if self.sponsor_skipped.len() > 500 {
                    self.sponsor_skipped.clear();
                }
                if self.sponsor_skipped.insert(format!("{id}:{}", seg.start)) {
                    self.mpv.command("seek", &[&format!("{:.2}", seg.end), "absolute"]).ok();
                    self.status = tr("SponsorBlock: trecho pulado").into();
                }
            }
        }

        // Sleep timer: after N minutes, or when the track changes.
        if self.sleep_until.is_some_and(|t| Instant::now() >= t) {
            self.sleep_until = None;
            self.mpv.set_property("pause", true).ok();
            self.status = tr("Timer de sono: pausado").into();
        }
        if self.sleep_end_track && self.last.0 >= 0 && self.pl.pos != self.last.0 {
            self.sleep_end_track = false;
            self.mpv.set_property("pause", true).ok();
            self.status = tr("Timer de sono: pausado").into();
        }
    }

    pub(crate) fn on_loudness(&mut self, id: String, db: Option<f32>) {
        if let (Some(p), Some(db)) = (&self.prefetch, db) {
            p.set_loudness(&id, db);
        }
        self.track_loudness.insert(id, db);
    }

    pub(crate) fn on_sponsor(&mut self, id: String, segs: Vec<sponsor::Segment>) {
        if self.sponsor.as_ref().is_some_and(|(sid, _)| *sid == id) {
            self.sponsor = Some((id, segs));
        }
    }

    pub(crate) fn set_sleep(&mut self, mins: Option<u32>) {
        self.sleep_end_track = false;
        match mins {
            Some(m) => {
                self.sleep_until = Some(Instant::now() + Duration::from_secs(u64::from(m) * 60));
                self.status = tf!("Timer de sono: {} min", m);
            }
            None => {
                self.sleep_until = None;
                self.status = tr("Timer de sono desligado").into();
            }
        }
    }

    pub(crate) fn sleep_at_track_end(&mut self) {
        self.sleep_until = None;
        self.sleep_end_track = true;
        self.status = tr("Vai pausar ao fim desta faixa").into();
    }

    // ---- Discord and `follow` ----

    /// Called when the track or pause state changed.
    pub(crate) fn announce(&mut self) {
        let (t, paused, time, dur) = (self.current().cloned(), self.pl.paused, self.pl.time, self.pl.dur);
        let presence = t.as_ref().filter(|_| !paused).map(|t| {
            let now = now_secs();
            discord::Presence {
                title: t.name.clone(),
                artist: ui::artists(t),
                album: t.album.as_ref().map(|a| a.name.clone()),
                art_url: t.cover.last().map(|c| c.url.clone()),
                track_url: yt_url(t),
                start_unix: Some(now.saturating_sub(time.max(0.0) as u64)),
                end_unix: (dur > 0.0).then(|| now + (dur - time).max(0.0) as u64),
            }
        });
        let app_id = self.s.discord_app_id.clone();
        self.discord.sync(self.s.discord_rpc, &app_id, presence);

        if self.followers.is_empty() {
            return;
        }
        let line = self.follow_line();
        if line != self.last_follow {
            self.last_follow = line.clone();
            self.followers.retain(|f| f.send(line.clone()).is_ok());
        }
    }

    fn follow_line(&self) -> String {
        match self.current() {
            Some(t) => json!({
                "event": "track", "id": t.id, "title": t.name, "artists": ui::artists(t),
                "album": t.album.as_ref().map(|a| a.name.clone()), "duration": self.pl.dur, "paused": self.pl.paused,
            }),
            None => json!({ "event": "idle" }),
        }
        .to_string()
    }

    pub(crate) fn add_follower(&mut self, f: Sender<String>) {
        if f.send(self.follow_line()).is_ok() {
            self.followers.push(f);
        }
    }

    // ---- Last.fm ----

    pub(crate) fn lastfm_start(&mut self) {
        let (key, secret) = (self.s.lastfm_api_key.clone(), self.s.lastfm_api_secret.clone());
        if key.trim().is_empty() || secret.trim().is_empty() {
            self.status = tr("Preencha a chave e o segredo da API do Last.fm").into();
            return;
        }
        self.status = tr("Abrindo o Last.fm…").into();
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        std::thread::spawn(move || {
            tx.send(Msg::LastFmToken(lastfm::get_token(&key, &secret))).ok();
            waker.wake();
        });
    }

    pub(crate) fn lastfm_token(&mut self, r: Result<String, String>) {
        match r {
            Ok(token) => {
                login::open_in(login::default_browser(), &lastfm::auth_url(&self.s.lastfm_api_key, &token));
                self.lastfm_pending_token = Some(token);
                self.status = tr("Autorize no navegador e confirme aqui").into();
            }
            Err(e) => self.status = tf!("Last.fm: {}", e),
        }
    }

    pub(crate) fn lastfm_complete(&mut self) {
        let Some(token) = self.lastfm_pending_token.clone() else {
            self.status = tr("Comece a conexão com o Last.fm primeiro").into();
            return;
        };
        let (key, secret) = (self.s.lastfm_api_key.clone(), self.s.lastfm_api_secret.clone());
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        std::thread::spawn(move || {
            tx.send(Msg::LastFmSession(lastfm::get_session(&key, &secret, &token))).ok();
            waker.wake();
        });
    }

    pub(crate) fn lastfm_session(&mut self, r: Result<(String, String), String>) {
        match r {
            Ok((key, name)) => {
                self.lastfm_pending_token = None;
                self.s.lastfm_session_key = key;
                self.s.lastfm_username = name.clone();
                self.s.save();
                self.status = tf!("Last.fm conectado: {}", name);
            }
            Err(e) => self.status = tf!("Last.fm: {}", e),
        }
    }

    pub(crate) fn lastfm_disconnect(&mut self) {
        self.lastfm_pending_token = None;
        self.s.lastfm_session_key.clear();
        self.s.lastfm_username.clear();
        self.s.save();
        self.status = tr("Last.fm desconectado").into();
    }

    // ---- batch actions, undo, lists ----

    pub(crate) fn batch_play_next(&mut self, tracks: Vec<TrackItem>) {
        if tracks.is_empty() {
            return;
        }
        if self.pl.pos < 0 {
            return self.play(tracks, 0);
        }
        // Each lands after the previous one, so the order holds.
        for t in tracks {
            self.play_next(t);
        }
    }

    pub(crate) fn batch_add_to(&mut self, playlist: String, tracks: Vec<TrackItem>) {
        if tracks.is_empty() {
            return;
        }
        if self.list.id == playlist {
            let l = Rc::make_mut(&mut self.list);
            l.tracks.extend(tracks.iter().cloned());
            l.set_ids.clear();
        }
        let q = self.q();
        let n = tracks.len();
        self.spawn(async move {
            let actions: Vec<_> = tracks.iter().map(|t| json!({ "action": "ACTION_ADD_VIDEO", "addedVideoId": t.id })).collect();
            yt_write(&q, "browse/edit_playlist", json!({ "playlistId": playlist, "actions": actions })).await?;
            Ok(Msg::Edited(tf!("{} faixas adicionadas à playlist", n)))
        });
    }

    pub(crate) fn batch_remove(&mut self, mut rows: Vec<(usize, TrackItem)>) {
        // From the bottom up, so earlier indexes stay valid.
        rows.sort_by_key(|r| std::cmp::Reverse(r.0));
        if let Some((_, t)) = rows.first() {
            self.undo = Some(UndoAction::PlaylistRestore(self.list.id.clone(), t.clone()));
        }
        for (i, t) in rows {
            self.remove_from_list(i, t);
        }
        self.selected.clear();
        self.sel_anchor = None;
    }

    pub(crate) fn undo(&mut self) {
        match self.undo.take() {
            Some(UndoAction::QueueRestore(q, pos)) => {
                let keep = usize::try_from(pos + 1).unwrap_or(0).min(q.len());
                self.set_upcoming(q[keep..].to_vec());
                self.status = tr("Fila restaurada").into();
            }
            Some(UndoAction::PlaylistRestore(id, t)) => {
                self.add_to(id, t);
                self.status = tr("Faixa devolvida à playlist").into();
            }
            None => self.status = tr("Nada para desfazer").into(),
        }
    }

    /// "Play next" / "add to queue" for a whole playlist or album.
    pub(crate) fn queue_list(&mut self, id: String, name: String, album: bool, next: bool) {
        self.play_gen += 1;
        let g = self.play_gen;
        let q = self.q();
        self.status = tf!("Carregando {}…", name);
        self.spawn(async move {
            let t = list_tracks(&q, &id, album).await?;
            Ok(if next { Msg::PlayNextBatch(g, t) } else { Msg::PlayAppend(g, t) })
        });
    }

    // ---- audio <-> video version of the playing song ----

    pub(crate) fn switch_audio_video(&mut self) {
        let Some(cur) = self.current().cloned() else { return };
        if let Some((_, other)) = self.video_alt.take_if(|(id, _)| *id == cur.id) {
            self.video_alt = Some((other.id.clone(), cur));
            self.swap_current(other);
            return;
        }
        let is_video = matches!(cur.track_type, rustypipe::model::TrackType::Video);
        self.status = tr("Procurando a outra versão…").into();
        let q = self.q();
        let text = format!("{} {}", ui::artists(&cur), cur.name);
        self.spawn(async move {
            let found = if is_video {
                q.music_search_tracks(&text).await?.items.items.into_iter().next()
            } else {
                q.music_search_videos(&text).await?.items.items.into_iter().next()
            };
            Ok(Msg::AltTrackFound(cur.id, found, !is_video))
        });
    }

    pub(crate) fn alt_found(&mut self, origin: String, found: Option<TrackItem>, _video: bool) {
        let Some(cur) = self.current().filter(|t| t.id == origin).cloned() else { return };
        match found {
            Some(alt) => {
                self.status = tf!("Versão: {}", alt.name);
                if let Some(p) = &self.prefetch {
                    p.want_fast(&self.s, &alt.id);
                }
                self.video_alt = Some((alt.id.clone(), cur));
                self.swap_current(alt);
            }
            None => self.status = tr("Não encontrei outra versão desta faixa.").into(),
        }
    }

    // ---- CLI verbs the `ytmfast` command adds ----

    /// Answers the verbs `ipc` doesn't handle itself; None = unknown verb.
    pub(crate) fn ipc_extra(&mut self, verb: &str, rest: &str) -> Option<String> {
        let err = |e: &str| format!("erro: {e}");
        let raw = rest == "--raw";
        Some(match verb {
            "lyrics" => {
                let Some(t) = self.current().cloned() else { return Some(err(tr("nada tocando"))) };
                self.load_lyrics();
                match &self.lyrics {
                    Some((id, Some(l))) if *id == t.id && !l.is_empty() => {
                        if raw {
                            json!({ "id": id, "synced": l.synced.iter().map(|(s, x)| json!({ "t": s, "text": x })).collect::<Vec<_>>(), "plain": l.plain }).to_string()
                        } else if l.synced.is_empty() {
                            l.plain.clone()
                        } else {
                            l.synced.iter().map(|(_, x)| x.as_str()).collect::<Vec<_>>().join("\n")
                        }
                    }
                    Some((id, Some(_))) if *id == t.id => return Some(err(tr("sem letra para esta faixa"))),
                    _ => return Some(err(tr("carregando a letra, tente de novo"))),
                }
            }
            "queue" => {
                if raw {
                    json!(self.queue.iter().map(|t| json!({ "id": t.id, "title": t.name, "artists": ui::artists(t) })).collect::<Vec<_>>()).to_string()
                } else {
                    let now = self.pl.pos;
                    self.queue
                        .iter()
                        .enumerate()
                        .map(|(i, t)| format!("{}{}. {} - {}", if i as i64 == now { "*" } else { " " }, i + 1, ui::artists(t), t.name))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
            "enqueue" | "play-next" => {
                let next = verb == "play-next";
                let link = if ipc::is_link(rest) {
                    ipc::parse_link(rest)
                } else if !rest.is_empty() && rest.len() <= 64 && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                    Some(ipc::Link::Track(rest.to_string()))
                } else {
                    None
                };
                match link {
                    Some(ipc::Link::Track(id)) => {
                        let t = placeholder_track(&id);
                        if next { self.play_next(t) } else { self.enqueue(vec![t]) }
                        let (q, id2) = (self.q(), id.clone());
                        self.spawn(async move {
                            Ok(match music_details(&q, &id2).await {
                                Ok(d) => Msg::TrackHydrated(id2, d.track),
                                Err(_) => Msg::Quiet,
                            })
                        });
                    }
                    Some(ipc::Link::Playlist(id)) => self.queue_list(id, tr("playlist").into(), false, next),
                    None => return Some(err(tr("informe um link ou id"))),
                }
                "ok".into()
            }
            "play-query" => {
                if rest.is_empty() {
                    return Some(err(tr("informe a busca")));
                }
                self.play_gen += 1;
                let g = self.play_gen;
                let (q, text) = (self.q(), rest.to_string());
                self.spawn(async move {
                    Ok(match q.music_search_tracks(&text).await?.items.items.into_iter().next() {
                        Some(t) => Msg::PlayRadio(g, t),
                        None => Msg::Error(tr("nada encontrado").into()),
                    })
                });
                "ok".into()
            }
            "sleep" => match rest {
                "off" | "0" => {
                    self.set_sleep(None);
                    "ok".into()
                }
                m => match m.parse::<u32>() {
                    Ok(m) if (1..=1440).contains(&m) => {
                        self.set_sleep(Some(m));
                        "ok".into()
                    }
                    _ => err(tr("informe os minutos (1-1440) ou off")),
                },
            },
            _ => return None,
        })
    }
}
