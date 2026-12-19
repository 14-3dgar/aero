//! Media element and Media Source Extensions natives (media.js) over
//! `crate::media`: players (one GStreamer pipeline per media element that
//! has a source) and SourceBuffer parsers with their track buffers, both
//! kept per agent thread by id.
use super::{Item, Items, native};
use crate::media::{
    demux::TrackKind,
    player::{self, Player},
    source::{self, SourceBuffer},
};
use std::{cell::RefCell, collections::HashMap};

struct PlayerEntry {
    player: Player,
    node: crate::dom::NodeId,
}

#[derive(Default)]
struct State {
    next: u32,
    players: HashMap<u32, PlayerEntry>,
    sources: HashMap<u32, SourceBuffer>,
}

impl State {
    fn id(&mut self) -> u32 {
        self.next = self.next.wrapping_add(1).max(1);
        self.next
    }
}

thread_local! { static STATE: RefCell<State> = RefCell::default(); }

fn with<R>(f: impl FnOnce(&mut State) -> anyhow::Result<R>) -> anyhow::Result<R> {
    STATE.with(|state| {
        let mut state = state
            .try_borrow_mut()
            .map_err(|_| anyhow::anyhow!("media state in use"))?;
        f(&mut state)
    })
}

/// Stops every player (a new document starts or the renderer closes).
pub(in crate::script) fn reset() {
    let old = STATE.with(|state| {
        state
            .try_borrow_mut()
            .ok()
            .map(|mut state| std::mem::take(&mut *state))
    });
    drop(old);
    crate::media::reset();
}

/// Codec names of a codecs parameter entry (RFC 6381 style).
fn codec_config(codec: &str) -> Option<crate::media::demux::CodecConfig> {
    use crate::media::demux::CodecConfig;
    let codec = codec.trim();
    let lower = codec.to_ascii_lowercase();
    let (kind, name) = match lower.split('.').next()? {
        "avc1" | "avc3" => (TrackKind::Video, "h264"),
        "hev1" | "hvc1" => (TrackKind::Video, "hevc"),
        "vp8" | "vp08" => (TrackKind::Video, "vp8"),
        "vp9" | "vp09" => (TrackKind::Video, "vp9"),
        "av01" => (TrackKind::Video, "av1"),
        "mp4a" if lower == "mp4a.69" || lower == "mp4a.6b" || lower == "mp4a.40.34" => {
            (TrackKind::Audio, "mp3")
        }
        "mp4a" => (TrackKind::Audio, "aac"),
        "mp3" => (TrackKind::Audio, "mp3"),
        "opus" => (TrackKind::Audio, "opus"),
        "vorbis" => (TrackKind::Audio, "vorbis"),
        "flac" => (TrackKind::Audio, "flac"),
        _ => return None,
    };
    Some(CodecConfig {
        kind,
        codec: name,
        // Opus caps need a header: a stereo one stands in.
        codec_data: (name == "opus").then(|| {
            let mut head = b"OpusHead".to_vec();
            head.extend([1, 2, 0, 0, 0x80, 0xbb, 0, 0, 0, 0, 0]);
            head
        }),
        width: 0,
        height: 0,
        rate: 0,
        channels: 0,
    })
}

/// Whether every codec of a MIME type's codecs parameter can be decoded:
/// Some(true) all can, Some(false) one cannot, None no codecs listed.
fn codecs_supported(mime: &str) -> Option<bool> {
    let parameters = mime.split_once(';')?.1;
    let codecs = parameters.split(';').find_map(|p| {
        let (key, value) = p.split_once('=')?;
        (key.trim().eq_ignore_ascii_case("codecs"))
            .then(|| value.trim().trim_matches('"').to_owned())
    })?;
    Some(
        codecs
            .split(',')
            .filter(|c| !c.trim().is_empty())
            .all(|codec| {
                codec_config(codec)
                    .and_then(|config| player::caps(&config))
                    .is_some_and(|caps| player::decodable(&caps))
            }),
    )
}

// `mediaCanPlay(type, mse)`: "probably", "maybe" or "" (canPlayType;
// MediaSource.isTypeSupported takes any non-empty answer).
native!(media_can_play, false, realm, |ctx| {
    thread_local! {
        static CACHE: RefCell<HashMap<(String, bool), &'static str>> = RefCell::default();
    }
    let mime = ctx.string(0)?;
    let mse = ctx.boolean(1);
    if let Some(answer) = CACHE.with(|c| c.borrow().get(&(mime.clone(), mse)).copied()) {
        return Ok(answer.to_owned());
    }
    let essence = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let known = if mse {
        source::container(&essence).is_some()
    } else {
        matches!(
            essence.as_str(),
            "video/mp4"
                | "audio/mp4"
                | "video/webm"
                | "audio/webm"
                | "audio/mpeg"
                | "audio/mp3"
                | "audio/ogg"
                | "video/ogg"
                | "audio/wav"
                | "audio/wave"
                | "audio/x-wav"
                | "audio/aac"
                | "audio/flac"
                | "audio/x-m4a"
                | "video/quicktime"
        )
    };
    let answer: &'static str = if !known || !player::available() {
        ""
    } else {
        match codecs_supported(&mime) {
            Some(true) => "probably",
            Some(false) => "",
            None => "maybe",
        }
    };
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() < 256 {
            c.insert((mime, mse), answer);
        }
    });
    Ok(answer.to_owned())
});

// `mediaPlayerUrl(video, url)`: a player for a media URL; its id.
native!(media_player_url, false, |ctx| {
    let node = ctx.node(0)?;
    let url = ctx.string(1)?;
    let player = Player::url(&url).map_err(|e| anyhow::anyhow!(e))?;
    with(|state| {
        crate::media::attach(node, player.shared.clone());
        let id = state.id();
        state.players.insert(id, PlayerEntry { player, node });
        Ok(id as i32)
    })
});

// `mediaPlayerSource(video, "id,id")`: a player for the tracks of these
// source buffers (the first video and the first audio track); its id.
native!(media_player_source, false, |ctx| {
    let node = ctx.node(0)?;
    let ids = ctx.string(1)?;
    with(|state| {
        let mut tracks = Vec::new();
        for kind in [TrackKind::Video, TrackKind::Audio] {
            let track = ids
                .split(',')
                .filter_map(|id| state.sources.get(&id.trim().parse().ok()?))
                .flat_map(|source| source.tracks.iter())
                .find(|track| track.0 == kind);
            if let Some((_, _, shared, config)) = track {
                tracks.push((shared.clone(), config.clone()));
            }
        }
        anyhow::ensure!(!tracks.is_empty(), "no tracks to play");
        let player = Player::tracks(&tracks).map_err(|e| anyhow::anyhow!(e))?;
        crate::media::attach(node, player.shared.clone());
        let id = state.id();
        state.players.insert(id, PlayerEntry { player, node });
        Ok(id as i32)
    })
});

fn player_op(
    ctx: &super::Ctx<'_>,
    f: impl FnOnce(&mut Player, &super::Ctx<'_>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let id = ctx.int(0)? as u32;
    with(|state| match state.players.get_mut(&id) {
        Some(entry) => f(&mut entry.player, ctx),
        None => Ok(()),
    })
}

native!(media_player_free, false, realm, |ctx| {
    let id = ctx.int(0)? as u32;
    let entry = with(|state| Ok(state.players.remove(&id)))?;
    if let Some(entry) = entry {
        crate::media::detach(entry.node, &entry.player.shared);
    }
    Ok(())
});

native!(media_player_play, false, realm, |ctx| {
    player_op(ctx, |player, ctx| {
        player.set_playing(ctx.boolean(1));
        Ok(())
    })
});

native!(media_player_seek, false, realm, |ctx| {
    player_op(ctx, |player, ctx| {
        player.seek(ctx.number(1)?);
        Ok(())
    })
});

native!(media_player_volume, false, realm, |ctx| {
    player_op(ctx, |player, ctx| {
        player.set_volume(ctx.number(1)?, ctx.boolean(2));
        Ok(())
    })
});

native!(media_player_rate, false, realm, |ctx| {
    player_op(ctx, |player, ctx| {
        player.set_rate(ctx.number(1)?);
        Ok(())
    })
});

// `mediaPlayerState(id)`: [position, duration or null, videoWidth,
// videoHeight, ended, error or null, pictures shown].
native!(media_player_state, false, realm, |ctx| {
    let id = ctx.int(0)? as u32;
    with(|state| {
        let Some(entry) = state.players.get_mut(&id) else {
            return Ok(Items(Vec::new()));
        };
        let player = &mut entry.player;
        player.poll();
        let (width, height) = player.video_size();
        let pictures = player
            .shared
            .count
            .load(std::sync::atomic::Ordering::Relaxed);
        Ok(Items(vec![
            Item::Num(player.position()),
            player.duration().map_or(Item::Null, Item::Num),
            Item::Int(width as i32),
            Item::Int(height as i32),
            Item::Int(i32::from(player.ended)),
            player.error.clone().map_or(Item::Null, Item::Str),
            Item::Num(pictures as f64),
        ]))
    })
});

// `mediaResized(video)`: the video's picture size changed, so its layout
// (natural size) must be computed again.
native!(media_resized, true, |ctx| {
    let node = ctx.node(0)?;
    ctx.document.get_mut(node);
    ctx.agent.touch();
    Ok(())
});

// `mediaSourceNew(type)`: a SourceBuffer parser for an MSE MIME type; its id.
native!(media_source_new, false, realm, |ctx| {
    let mime = ctx.string(0)?;
    let buffer =
        SourceBuffer::new(&mime).ok_or_else(|| anyhow::anyhow!("unsupported type {mime}"))?;
    with(|state| {
        let id = state.id();
        state.sources.insert(id, buffer);
        Ok(id as i32)
    })
});

fn source_op<R>(
    ctx: &super::Ctx<'_>,
    f: impl FnOnce(&mut SourceBuffer, &super::Ctx<'_>) -> anyhow::Result<R>,
) -> anyhow::Result<R> {
    let id = ctx.int(0)? as u32;
    with(|state| {
        let source = state
            .sources
            .get_mut(&id)
            .ok_or_else(|| anyhow::anyhow!("no such source buffer"))?;
        f(source, ctx)
    })
}

// `mediaSourceAppend(id, bytes)`: parses appended bytes. Returns
// [track kinds ("video,audio") or null, initialization duration or null,
// highest end appended or null]; throws on a parse error.
native!(media_source_append, false, realm, |ctx| {
    source_op(ctx, |source, ctx| {
        let appended = source
            .append(ctx.bytes(1)?)
            .map_err(|e| anyhow::anyhow!(e))?;
        let (kinds, duration) = match appended.init {
            Some((kinds, duration)) => {
                let kinds: Vec<&str> = kinds
                    .iter()
                    .map(|k| match k {
                        TrackKind::Video => "video",
                        TrackKind::Audio => "audio",
                    })
                    .collect();
                (
                    Item::Str(kinds.join(",")),
                    duration.map_or(Item::Null, Item::Num),
                )
            }
            None => (Item::Null, Item::Null),
        };
        Ok(Items(vec![
            kinds,
            duration,
            appended.end.map_or(Item::Null, Item::Num),
        ]))
    })
});

// `mediaSourceEvict(id, now, bytes)`: makes room for an append; false
// when the buffer stays full (QuotaExceededError).
native!(media_source_evict, false, realm, |ctx| {
    source_op(ctx, |source, ctx| {
        let now = ctx.number(1)?;
        let raw_size = ctx.number(2)?;
        let size = if raw_size.is_finite() && raw_size > 0. {
            raw_size as usize
        } else if raw_size.is_infinite() && raw_size.is_sign_positive() {
            usize::MAX
        } else {
            0
        };
        Ok(source.evict(now, size))
    })
});

// `mediaSourceBuffered(id, ended)`: buffered ranges as [start, end, ...].
native!(media_source_buffered, false, realm, |ctx| {
    source_op(ctx, |source, ctx| {
        Ok(Items(
            source
                .buffered(ctx.boolean(1))
                .into_iter()
                .flat_map(|(s, e)| [Item::Num(s), Item::Num(e)])
                .collect(),
        ))
    })
});

native!(media_source_remove, false, realm, |ctx| {
    source_op(ctx, |source, ctx| {
        source.remove(ctx.number(1)?, ctx.number(2)?);
        Ok(())
    })
});

native!(media_source_abort, false, realm, |ctx| {
    source_op(ctx, |source, _| {
        source.reset_parser();
        Ok(())
    })
});

// `mediaSourceSet(id, key, value)`: "offset", "windowStart", "windowEnd"
// (numbers) or "sequence" (boolean).
native!(media_source_set, false, realm, |ctx| {
    source_op(ctx, |source, ctx| {
        match ctx.string(1)?.as_str() {
            "offset" => source.set_timestamp_offset(ctx.number(2)?),
            "windowStart" => source.window_start = ctx.number(2)?,
            "windowEnd" => source.window_end = ctx.number(2)?,
            "sequence" => source.set_sequence(ctx.boolean(2)),
            key => anyhow::bail!("unknown source buffer setting {key}"),
        }
        Ok(())
    })
});

// `mediaSourceOffset(id)`: timestampOffset as coded frame processing left it.
native!(media_source_offset, false, realm, |ctx| {
    source_op(ctx, |source, _| Ok(source.timestamp_offset))
});

// `mediaSourceEnded(id, ended)`: no more frames will (or may again) arrive.
native!(media_source_ended, false, realm, |ctx| {
    source_op(ctx, |source, ctx| {
        let ended = ctx.boolean(1);
        for (_, _, shared, _) in &source.tracks {
            let mut buffer = shared.lock();
            buffer.ended = ended;
            buffer.generation += 1;
            drop(buffer);
            shared.changed.notify_all();
        }
        Ok(())
    })
});

native!(media_source_free, false, realm, |ctx| {
    let id = ctx.int(0)? as u32;
    with(|state| {
        state.sources.remove(&id);
        Ok(())
    })
});
