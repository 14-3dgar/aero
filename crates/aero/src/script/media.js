  // Audio and video: HTMLMediaElement, HTMLAudioElement, HTMLVideoElement,
  // MediaSource, SourceBuffer(List), TimeRanges, MediaError and
  // VideoPlaybackQuality. Playback runs natively (bindings/media.rs): a
  // player per element with a source decodes with GStreamer and paints its
  // pictures into the element's box. Media Source Extensions parse appended
  // segments natively into track buffers the player reads.
  // The element's state machine runs here: each rendering step polls the
  // players (realm.mediaStep) and moves readyState, the official playback
  // position, seeking, stalls and the end of playback forward, firing the
  // spec's events. Simplified: no text, audio or video track lists,
  // preload only distinguishes none (fetching waits for play()), every
  // autoplay allowed.
  // References: https://html.spec.whatwg.org/#media-elements,
  // https://w3c.github.io/media-source/.
  {
    const MEDIA_TAGS = ['audio', 'video'];
    const DOM_SOURCE = 1;
    const [HAVE_NOTHING, HAVE_METADATA, HAVE_CURRENT_DATA, HAVE_FUTURE_DATA, HAVE_ENOUGH_DATA] = [0, 1, 2, 3, 4];
    const [NETWORK_EMPTY, NETWORK_IDLE, NETWORK_LOADING, NETWORK_NO_SOURCE] = [0, 1, 2, 3];
    const queue = (target, type) => postTask(DOM_SOURCE, () => fireEvent(target, type, {bubbles: false, cancelable: false}));
    const invalidState = message => new DOMException(message, 'InvalidStateError');

    class TimeRanges {
      #ranges;
      constructor(token, ranges) {
        if (token !== TimeRanges) throw new TypeError('Illegal constructor');
        this.#ranges = ranges;
      }
      get length() { return this.#ranges.length; }
      start(index) {
        index >>>= 0;
        if (index >= this.#ranges.length) throw new DOMException('Index out of range', 'IndexSizeError');
        return this.#ranges[index][0];
      }
      end(index) {
        index >>>= 0;
        if (index >= this.#ranges.length) throw new DOMException('Index out of range', 'IndexSizeError');
        return this.#ranges[index][1];
      }
    }
    const timeRanges = ranges => new TimeRanges(TimeRanges, ranges);
    const pairs = flat => {
      const ranges = [];
      for (let i = 0; i + 1 < flat.length; i += 2) ranges.push([flat[i], flat[i + 1]]);
      return ranges;
    };
    const intersect = (a, b) => {
      const out = [];
      for (const [s0, e0] of a) for (const [s1, e1] of b) {
        const s = Math.max(s0, s1), e = Math.min(e0, e1);
        if (s < e) out.push([s, e]);
      }
      return out.sort((x, y) => x[0] - y[0]);
    };
    // Gaps under this are played through (frames whose times do not quite meet).
    const GAP = 0.25;
    const rangeAt = (ranges, time) => ranges.find(([s, e]) => time >= s - 0.05 && time < e);

    class MediaError {
      #code; #message;
      constructor(token, code, message) {
        if (token !== MediaError) throw new TypeError('Illegal constructor');
        this.#code = code; this.#message = message;
      }
      get code() { return this.#code; }
      get message() { return this.#message; }
    }
    const errorCodes = {MEDIA_ERR_ABORTED: 1, MEDIA_ERR_NETWORK: 2, MEDIA_ERR_DECODE: 3, MEDIA_ERR_SRC_NOT_SUPPORTED: 4};
    for (const [key, value] of Object.entries(errorCodes)) {
      Object.defineProperty(MediaError, key, {value, enumerable: true});
      Object.defineProperty(MediaError.prototype, key, {value, enumerable: true});
    }

    class VideoPlaybackQuality {
      #time; #total;
      constructor(token, time, total) {
        if (token !== VideoPlaybackQuality) throw new TypeError('Illegal constructor');
        this.#time = time; this.#total = total;
      }
      get creationTime() { return this.#time; }
      get totalVideoFrames() { return this.#total; }
      get droppedVideoFrames() { return 0; }
      get corruptedVideoFrames() { return 0; }
    }

    // Per-element state, created on first use.
    const states = K.table('mediaElements');
    const stateOf = element => {
      let state = states.get(element);
      if (state === undefined) {
        state = {
          player: 0, networkState: NETWORK_EMPTY, readyState: HAVE_NOTHING, paused: true, seeking: false,
          position: 0, duration: NaN, volume: 1, muted: null, playbackRate: 1, defaultPlaybackRate: 1,
          error: null, currentSrc: '', source: null, mediaSource: null, ended: false, endedFired: false,
          promises: [], selection: null, lastTimeUpdate: 0, width: 0, height: 0, pictures: 0,
          metadata: false, playing: false, waiting: false, seekTarget: null, seekIssued: 0,
          startPosition: 0, created: performance.now(),
        };
        states.set(element, state);
        active.add(element);
        watch();
      }
      return state;
    };
    // Elements with state; the rendering step looks after them.
    const active = new Set();
    // The elements are polled on an internal timer: often while one plays
    // or changes state, rarely otherwise (to notice new sources).
    const internalTimeout = globalThis.setTimeout;
    let polling = false;
    const watch = () => {
      if (polling || realm.discarded) return;
      polling = true;
      const tick = () => {
        let busy = false;
        try { busy = realm.mediaStep(); } catch (error) { reportException(error); }
        if (!realm.discarded) internalTimeout(tick, busy ? 16 : 250);
      };
      internalTimeout(tick, 0);
    };
    const isVideo = element => kindOf(element).local === 'video';
    const mutedOf = (element, state) => state.muted ?? N.hasAttribute(handleOf(element), 'muted');
    const settlePromises = (state, error) => {
      const promises = state.promises.splice(0);
      for (const {resolve, reject} of promises) error ? reject(error) : resolve();
    };

    // The source the resource selection algorithm picks: the src attribute,
    // else the first <source> child whose type may play. [url, type].
    const selectSource = element => {
      const handle = handleOf(element);
      const src = N.getAttribute(handle, 'src');
      if (src !== null) return [src, null];
      for (const child of childElements(handle, ['source'])) {
        const url = N.getAttribute(child, 'src');
        if (url === null || url === '') continue;
        const type = N.getAttribute(child, 'type');
        if (type !== null && type.trim() !== '' && N.mediaCanPlay(type, false) === '') continue;
        return [url, type];
      }
      return null;
    };
    const resolveUrl = (element, url) => N.urlParse(url, nodeBaseURL(handleOf(element)))?.[HREF] ?? null;

    const stopPlayer = state => {
      if (state.player) N.mediaPlayerFree(state.player);
      state.player = 0;
      state.playing = false;
    };
    const updatePlayer = (element, state) => {
      if (!state.player) return;
      const play = !state.paused && !state.ended && !state.seeking && state.readyState >= HAVE_FUTURE_DATA;
      if (play !== state.playing) {
        state.playing = play;
        N.mediaPlayerPlay(state.player, play);
      }
    };
    const applyVolume = (element, state) => {
      if (state.player) N.mediaPlayerVolume(state.player, state.volume, mutedOf(element, state));
    };

    // The media element load algorithm (§4.8.11.5), abridged.
    const load = element => {
      const state = stateOf(element);
      if (state.networkState === NETWORK_LOADING || state.networkState === NETWORK_IDLE) queue(element, 'abort');
      if (state.networkState !== NETWORK_EMPTY) {
        queue(element, 'emptied');
        stopPlayer(state);
        if (state.mediaSource) detachSource(state.mediaSource);
        state.mediaSource = null;
        state.networkState = NETWORK_EMPTY;
        state.readyState = HAVE_NOTHING;
        if (!state.paused) {
          state.paused = true;
          settlePromises(state, new DOMException('The play() request was interrupted by a new load request.', 'AbortError'));
        }
        state.seeking = false;
        state.position = 0;
        state.startPosition = 0;
        if (!Number.isNaN(state.duration)) { state.duration = NaN; queue(element, 'durationchange'); }
      }
      state.playbackRate = state.defaultPlaybackRate;
      state.error = null;
      state.ended = false; state.endedFired = false;
      state.metadata = false; state.width = 0; state.height = 0; state.pictures = 0;
      state.waiting = false; state.seekTarget = null; state.suspended = null;
      selectResource(element, state);
    };

    const selectResource = (element, state) => {
      const selected = selectSource(element);
      state.selection = selected?.[0] ?? null;
      if (selected === null) { state.networkState = NETWORK_EMPTY; return; }
      state.networkState = NETWORK_LOADING;
      queue(element, 'loadstart');
      const url = resolveUrl(element, selected[0]);
      const fail = message => {
        state.error = new MediaError(MediaError, 4, message);
        state.networkState = NETWORK_NO_SOURCE;
        queue(element, 'error');
        settlePromises(state, new DOMException(message, 'NotSupportedError'));
      };
      if (url === null) { fail('MEDIA_ELEMENT_ERROR: Invalid URL'); return; }
      state.currentSrc = url;
      const mediaSource = url.startsWith('blob:') ? K.stores.get('mediaSource')?.get(url) : undefined;
      if (mediaSource !== undefined) {
        if (sourceState(mediaSource).readyState !== 'closed') { fail('MEDIA_ELEMENT_ERROR: MediaSource is in use'); return; }
        state.mediaSource = mediaSource;
        attachSource(mediaSource, element);
        return;
      }
      if (url.startsWith('blob:')) { fail('MEDIA_ELEMENT_ERROR: Blob URLs of files are not supported'); return; }
      // preload=none without autoplay: the resource fetch algorithm suspends
      // until playback is asked for (no pipeline, no decoders loaded).
      const handle = handleOf(element);
      if (state.paused && !N.hasAttribute(handle, 'autoplay') && N.getAttribute(handle, 'preload')?.trim().toLowerCase() === 'none') {
        state.suspended = url;
        state.networkState = NETWORK_IDLE;
        queue(element, 'suspend');
        return;
      }
      openPlayer(element, state, url, fail);
    };
    const openPlayer = (element, state, url, fail) => {
      state.suspended = null;
      state.networkState = NETWORK_LOADING;
      try {
        state.player = N.mediaPlayerUrl(handleOf(element), url);
      } catch (error) {
        fail(`MEDIA_ELEMENT_ERROR: ${error.message}`);
        return;
      }
      applyVolume(element, state);
      if (state.playbackRate !== 1) N.mediaPlayerRate(state.player, state.playbackRate);
    };

    const setReadyState = (element, state, ready) => {
      const old = state.readyState;
      if (ready === old) return;
      state.readyState = ready;
      if (old === HAVE_NOTHING && ready >= HAVE_METADATA) {
        if (!state.metadata) {
          state.metadata = true;
          queue(element, 'durationchange');
          if (isVideo(element)) queue(element, 'resize');
          queue(element, 'loadedmetadata');
          if (state.startPosition > 0) seek(element, state, state.startPosition);
        }
      }
      if (old < HAVE_CURRENT_DATA && ready >= HAVE_CURRENT_DATA && !state.loadedData) {
        state.loadedData = true;
        queue(element, 'loadeddata');
      }
      if (old >= HAVE_FUTURE_DATA && ready <= HAVE_CURRENT_DATA && !state.paused && !state.ended) {
        // Stalled: playback waits for data.
        state.waiting = true;
        queue(element, 'timeupdate');
        queue(element, 'waiting');
      }
      if (old <= HAVE_CURRENT_DATA && ready >= HAVE_FUTURE_DATA) {
        queue(element, 'canplay');
        if (!state.paused) {
          state.waiting = false;
          queue(element, 'playing');
          postTask(DOM_SOURCE, () => settlePromises(state, null));
        }
      }
      if (ready === HAVE_ENOUGH_DATA && old < HAVE_ENOUGH_DATA) {
        queue(element, 'canplaythrough');
        if (state.paused && state.autoplaying !== false && N.hasAttribute(handleOf(element), 'autoplay')) {
          state.autoplaying = false;
          state.paused = false;
          queue(element, 'play');
          queue(element, 'playing');
        }
      }
    };

    // Seeking (§4.8.11.9), abridged: the player restarts at the new
    // position; seeked fires once it is buffered (MSE) or reached.
    const seek = (element, state, time) => {
      if (state.readyState === HAVE_NOTHING) { state.startPosition = time; return; }
      const duration = durationOf(element, state);
      if (Number.isFinite(duration) && time > duration) time = duration;
      if (time < 0) time = 0;
      state.seeking = true;
      state.ended = false; state.endedFired = false;
      state.position = time;
      state.seekTarget = time;
      state.seekIssued = performance.now();
      queue(element, 'seeking');
      if (state.player) {
        if (state.playing) { state.playing = false; N.mediaPlayerPlay(state.player, false); }
        N.mediaPlayerSeek(state.player, time);
      }
    };

    const durationOf = (element, state) => state.mediaSource ? sourceState(state.mediaSource).duration : state.duration;
    const bufferedOf = (element, state) => {
      if (state.mediaSource) return mediaSourceBuffered(state.mediaSource);
      if (state.player && Number.isFinite(state.duration) && state.readyState >= HAVE_METADATA) return [[0, state.duration]];
      return [];
    };

    // One element's step: player state, readyState, position and events.
    const step = (element, state, now) => {
      if (!state.player && !state.mediaSource) return false;
      let ready = state.readyState;
      let polled = null;
      if (state.player) {
        polled = N.mediaPlayerState(state.player);
        const [position, duration, width, height, ended, error, pictures] = polled;
        if (error !== null && state.error === null) {
          state.error = new MediaError(MediaError, state.readyState === HAVE_NOTHING ? 4 : 3, error);
          stopPlayer(state);
          state.networkState = state.readyState === HAVE_NOTHING ? NETWORK_NO_SOURCE : NETWORK_IDLE;
          queue(element, 'error');
          settlePromises(state, new DOMException(error, 'NotSupportedError'));
          return false;
        }
        if ((width !== state.width || height !== state.height) && width > 0) {
          const first = state.width === 0;
          state.width = width; state.height = height;
          if (isVideo(element)) N.mediaResized(handleOf(element));
          if (!first || state.metadata) queue(element, 'resize');
        }
        state.pictures = pictures;
        if (!state.mediaSource) {
          if (duration !== null && duration !== state.duration && duration > 0) {
            const known = !Number.isNaN(state.duration);
            state.duration = duration;
            if (known || state.metadata) queue(element, 'durationchange');
          }
          // Playbin: metadata once something decoded or the duration is known.
          if (ready === HAVE_NOTHING && (pictures > 0 || (duration !== null && !isVideo(element)))) ready = HAVE_ENOUGH_DATA;
          if (ended && !state.ended && ready >= HAVE_METADATA) state.ended = true;
        }
        // While playing the position only moves forward (the pipeline may
        // report its segment start right after a seek or a start).
        if (state.playing && !state.seeking) state.position = Math.max(state.position, position);
        if (state.seeking && state.seekTarget !== null && !state.mediaSource) {
          if (Math.abs(position - state.seekTarget) < 0.5 || now - state.seekIssued > 3000) {
            state.seeking = false; state.seekTarget = null;
            queue(element, 'timeupdate'); queue(element, 'seeked');
          }
        }
      }
      if (state.mediaSource) {
        const source = sourceState(state.mediaSource);
        if (!source.metadata) ready = HAVE_NOTHING;
        else {
          const buffered = mediaSourceBuffered(state.mediaSource);
          const duration = source.duration;
          const at = state.position;
          const range = rangeAt(buffered, at);
          const ended = source.readyState === 'ended';
          const end = Number.isFinite(duration) ? duration : Infinity;
          if (!range) ready = HAVE_METADATA;
          else {
            const ahead = range[1] - at;
            const toEnd = ended && range[1] >= (buffered[buffered.length - 1]?.[1] ?? 0) - 0.01;
            ready = toEnd || ahead >= 3 || range[1] >= end - 0.05 ? HAVE_ENOUGH_DATA : ahead > 0.1 ? HAVE_FUTURE_DATA : HAVE_CURRENT_DATA;
          }
          if (state.seeking && range && state.readyState >= HAVE_METADATA) {
            state.seeking = false; state.seekTarget = null;
            queue(element, 'timeupdate'); queue(element, 'seeked');
          }
          // The end of the media: the position reached the end of an ended stream.
          if (ended && !state.seeking && buffered.length) {
            const last = buffered[buffered.length - 1][1];
            if (at >= Math.min(last, end) - 0.05 || polled?.[4]) state.ended = true;
          }
          // Play through small gaps between buffered ranges.
          if (!range && !state.seeking && state.playing === false && !state.paused) {
            const next = buffered.find(([s]) => s > at && s - at < GAP);
            if (next) seek(element, state, next[0]);
          }
        }
      }
      setReadyState(element, state, ready);
      if (state.ended && !state.endedFired) {
        if (N.hasAttribute(handleOf(element), 'loop')) {
          state.ended = false;
          seek(element, state, 0);
        } else {
          state.endedFired = true;
          const duration = durationOf(element, state);
          if (Number.isFinite(duration)) state.position = duration;
          queue(element, 'timeupdate');
          if (!state.paused) { state.paused = true; queue(element, 'pause'); }
          queue(element, 'ended');
        }
      }
      updatePlayer(element, state);
      if (state.playing && now - state.lastTimeUpdate >= 250) {
        state.lastTimeUpdate = now;
        queue(element, 'timeupdate');
      }
      // Keep stepping while something can change by itself.
      return state.playing || state.seeking || state.readyState < HAVE_FUTURE_DATA || !state.paused;
    };

    // Documents are scanned for media elements whose source changed at
    // most this often (ms): a query over a large document every frame costs.
    const SCAN_INTERVAL = 250;
    let lastScan = -Infinity;
    realm.mediaStep = () => {
      const now = performance.now();
      let busy = false;
      // Elements whose source changed since the last scan load again.
      if (now - lastScan >= SCAN_INTERVAL && N.hasMedia(handleOf(document))) {
        lastScan = now;
        for (const handle of N.queryAll(handleOf(document), 'video, audio')) {
          const element = wrap(handle);
          if (kindOf(element).namespace !== HTML_NS) continue;
          const state = states.get(element);
          const selected = selectSource(element)?.[0] ?? null;
          if (state === undefined) { if (selected !== null) load(element); continue; }
          if (selected !== null && selected !== state.selection && N.getAttribute(handle, 'src') !== null) load(element);
          else if (state.networkState === NETWORK_EMPTY && selected !== null) load(element);
        }
      }
      for (const element of active) {
        const state = states.get(element);
        if (state === undefined) { active.delete(element); continue; }
        try {
          if (step(element, state, now)) busy = true;
        } catch (error) { reportException(error); }
      }
      return busy;
    };
    realm.checkMedia = () => {
      if (!polling && N.hasMedia(handleOf(document))) watch();
    };

    const HTMLMediaElement = defineInterface('HTMLMediaElement', [], {members: {
      get error() { htmlHandle(this, MEDIA_TAGS); return stateOf(this).error; },
      get currentSrc() { htmlHandle(this, MEDIA_TAGS); return stateOf(this).currentSrc; },
      get srcObject() { htmlHandle(this, MEDIA_TAGS); return null; },
      set srcObject(value) {
        htmlHandle(this, MEDIA_TAGS);
        if (value !== null) throw new TypeError('MediaStream sources are not supported');
      },
      get networkState() { htmlHandle(this, MEDIA_TAGS); return stateOf(this).networkState; },
      get buffered() { htmlHandle(this, MEDIA_TAGS); const state = stateOf(this); return timeRanges(bufferedOf(this, state)); },
      get readyState() { htmlHandle(this, MEDIA_TAGS); return stateOf(this).readyState; },
      get seeking() { htmlHandle(this, MEDIA_TAGS); return stateOf(this).seeking; },
      get currentTime() {
        htmlHandle(this, MEDIA_TAGS);
        const state = stateOf(this);
        return state.readyState === HAVE_NOTHING ? state.startPosition : state.position;
      },
      set currentTime(value) {
        htmlHandle(this, MEDIA_TAGS);
        value = Number(value);
        if (!Number.isFinite(value)) throw new TypeError("Failed to set the 'currentTime' property on 'HTMLMediaElement': The provided double value is non-finite.");
        seek(this, stateOf(this), value);
      },
      fastSeek(time) { htmlHandle(this, MEDIA_TAGS); this.currentTime = time; },
      get duration() { htmlHandle(this, MEDIA_TAGS); const state = stateOf(this); return state.readyState === HAVE_NOTHING ? NaN : durationOf(this, state); },
      getStartDate() { htmlHandle(this, MEDIA_TAGS); return new Date(NaN); },
      get paused() { htmlHandle(this, MEDIA_TAGS); return stateOf(this).paused; },
      get defaultPlaybackRate() { htmlHandle(this, MEDIA_TAGS); return stateOf(this).defaultPlaybackRate; },
      set defaultPlaybackRate(value) {
        htmlHandle(this, MEDIA_TAGS);
        const state = stateOf(this);
        state.defaultPlaybackRate = Number(value);
        queue(this, 'ratechange');
      },
      get playbackRate() { htmlHandle(this, MEDIA_TAGS); return stateOf(this).playbackRate; },
      set playbackRate(value) {
        htmlHandle(this, MEDIA_TAGS);
        value = Number(value);
        if (!Number.isFinite(value)) throw new TypeError('playbackRate must be finite');
        if (value < 0 || value > 16) throw new DOMException(`The provided playback rate (${value}) is not in the supported playback range.`, 'NotSupportedError');
        const state = stateOf(this);
        if (state.playbackRate === value) return;
        state.playbackRate = value;
        if (state.player && value > 0) N.mediaPlayerRate(state.player, value);
        queue(this, 'ratechange');
      },
      get preservesPitch() { htmlHandle(this, MEDIA_TAGS); return true; },
      set preservesPitch(value) { htmlHandle(this, MEDIA_TAGS); },
      get played() { htmlHandle(this, MEDIA_TAGS); return timeRanges([]); },
      get seekable() {
        htmlHandle(this, MEDIA_TAGS);
        const state = stateOf(this);
        const duration = durationOf(this, state);
        if (state.readyState === HAVE_NOTHING) return timeRanges([]);
        if (Number.isFinite(duration)) return timeRanges([[0, duration]]);
        const buffered = bufferedOf(this, state);
        return timeRanges(buffered.length ? [[buffered[0][0], buffered[buffered.length - 1][1]]] : []);
      },
      get ended() {
        htmlHandle(this, MEDIA_TAGS);
        const state = stateOf(this);
        return state.ended && state.readyState >= HAVE_METADATA;
      },
      get volume() { htmlHandle(this, MEDIA_TAGS); return stateOf(this).volume; },
      set volume(value) {
        htmlHandle(this, MEDIA_TAGS);
        value = Number(value);
        if (!Number.isFinite(value)) throw new TypeError('volume must be finite');
        if (value < 0 || value > 1) throw new DOMException(`The volume provided (${value}) is outside the range [0, 1].`, 'IndexSizeError');
        const state = stateOf(this);
        if (state.volume === value) return;
        state.volume = value;
        applyVolume(this, state);
        queue(this, 'volumechange');
      },
      get muted() { htmlHandle(this, MEDIA_TAGS); return mutedOf(this, stateOf(this)); },
      set muted(value) {
        htmlHandle(this, MEDIA_TAGS);
        const state = stateOf(this);
        value = Boolean(value);
        if (mutedOf(this, state) === value) { state.muted = value; return; }
        state.muted = value;
        applyVolume(this, state);
        queue(this, 'volumechange');
      },
      play() {
        htmlHandle(this, MEDIA_TAGS);
        const state = stateOf(this);
        if (state.error !== null && state.error.code === 4) {
          return Promise.reject(new DOMException('The element has no supported sources.', 'NotSupportedError'));
        }
        const promise = new Promise((resolve, reject) => state.promises.push({resolve, reject}));
        if (state.networkState === NETWORK_EMPTY) load(this);
        if (state.suspended) {
          const url = state.suspended;
          openPlayer(this, state, url, message => {
            state.error = new MediaError(MediaError, 4, message);
            state.networkState = NETWORK_NO_SOURCE;
            queue(this, 'error');
            settlePromises(state, new DOMException(message, 'NotSupportedError'));
          });
        }
        if (state.ended && state.endedFired) seek(this, state, 0);
        if (state.paused) {
          state.paused = false;
          state.autoplaying = false;
          queue(this, 'play');
          if (state.readyState <= HAVE_CURRENT_DATA) { state.waiting = true; queue(this, 'waiting'); }
          else { queue(this, 'playing'); postTask(DOM_SOURCE, () => settlePromises(state, null)); }
        } else if (state.readyState >= HAVE_FUTURE_DATA) {
          postTask(DOM_SOURCE, () => settlePromises(state, null));
        }
        updatePlayer(this, state);
        return promise;
      },
      pause() {
        htmlHandle(this, MEDIA_TAGS);
        const state = stateOf(this);
        if (state.networkState === NETWORK_EMPTY) load(this);
        state.autoplaying = false;
        if (!state.paused) {
          state.paused = true;
          queue(this, 'timeupdate');
          queue(this, 'pause');
          const promises = state.promises.splice(0);
          postTask(DOM_SOURCE, () => {
            for (const {reject} of promises) reject(new DOMException('The play() request was interrupted by a call to pause().', 'AbortError'));
          });
        }
        updatePlayer(this, state);
      },
      load() { htmlHandle(this, MEDIA_TAGS); load(this); },
      canPlayType(type) { htmlHandle(this, MEDIA_TAGS); return N.mediaCanPlay(String(type), false); },
      addTextTrack() { htmlHandle(this, MEDIA_TAGS); throw new DOMException('Text tracks are not supported', 'NotSupportedError'); },
      get textTracks() { htmlHandle(this, MEDIA_TAGS); return emptyTrackList(); },
      get audioTracks() { htmlHandle(this, MEDIA_TAGS); return emptyTrackList(); },
      get videoTracks() { htmlHandle(this, MEDIA_TAGS); return emptyTrackList(); },
      get mediaKeys() { htmlHandle(this, MEDIA_TAGS); return null; },
      setMediaKeys(keys) {
        htmlHandle(this, MEDIA_TAGS);
        return keys === null ? Promise.resolve() : Promise.reject(new DOMException('Encrypted media is not supported', 'NotSupportedError'));
      },
      get sinkId() { htmlHandle(this, MEDIA_TAGS); return ''; },
      setSinkId(id) { htmlHandle(this, MEDIA_TAGS); return String(id) === '' ? Promise.resolve() : Promise.reject(new DOMException('Audio output devices are not supported', 'NotFoundError')); },
    }, reflect: {src: ['url'], autoplay: ['boolean'], loop: ['boolean'], controls: ['boolean'], defaultMuted: ['boolean', 'muted'],
      preload: ['string'], crossOrigin: ['string', 'crossorigin']}});
    for (const [key, value] of Object.entries({NETWORK_EMPTY, NETWORK_IDLE, NETWORK_LOADING, NETWORK_NO_SOURCE,
      HAVE_NOTHING, HAVE_METADATA, HAVE_CURRENT_DATA, HAVE_FUTURE_DATA, HAVE_ENOUGH_DATA})) {
      Object.defineProperty(HTMLMediaElement, key, {value, enumerable: true});
      Object.defineProperty(HTMLMediaElement.prototype, key, {value, enumerable: true});
    }
    // Setting src loads at once (detached elements have no rendering step to notice).
    const srcDescriptor = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'src');
    Object.defineProperty(HTMLMediaElement.prototype, 'src', {...srcDescriptor, set(value) {
      srcDescriptor.set.call(this, value);
      load(this);
    }});
    const emptyTrackList = () => {
      const list = new EventTarget();
      Object.defineProperties(list, {
        length: {value: 0}, getTrackById: {value: () => null},
        onchange: {value: null, writable: true}, onaddtrack: {value: null, writable: true}, onremovetrack: {value: null, writable: true},
      });
      return list;
    };
    defineInterface('HTMLAudioElement', ['audio'], {parent: HTMLMediaElement});
    defineInterface('HTMLVideoElement', ['video'], {parent: HTMLMediaElement, reflect: {width: ['unsigned', 'width', 0],
      height: ['unsigned', 'height', 0], poster: ['url'], playsInline: ['boolean', 'playsinline'],
      disablePictureInPicture: ['boolean', 'disablepictureinpicture']},
      members: {
        get videoWidth() { htmlHandle(this, ['video']); return stateOf(this).width; },
        get videoHeight() { htmlHandle(this, ['video']); return stateOf(this).height; },
        getVideoPlaybackQuality() {
          htmlHandle(this, ['video']);
          return new VideoPlaybackQuality(VideoPlaybackQuality, performance.now(), stateOf(this).pictures);
        },
        requestVideoFrameCallback(callback) {
          htmlHandle(this, ['video']);
          return requestAnimationFrame(time => callback(time, {presentationTime: time, expectedDisplayTime: time,
            width: stateOf(this).width, height: stateOf(this).height, mediaTime: stateOf(this).position, presentedFrames: stateOf(this).pictures}));
        },
        cancelVideoFrameCallback(handle) { htmlHandle(this, ['video']); cancelAnimationFrame(handle); },
      }});

    // Media Source Extensions.
    const sourceStates = K.table('mediaSources');
    const sourceState = source => {
      const state = sourceStates.get(source);
      if (state === undefined) throw new TypeError('Illegal invocation');
      return state;
    };
    const bufferStates = K.table('sourceBuffers');
    const bufferState = buffer => {
      const state = bufferStates.get(buffer);
      if (state === undefined) throw new TypeError('Illegal invocation');
      return state;
    };
    const fire = (target, type) => fireEvent(target, type, {bubbles: false, cancelable: false});
    const queueFire = (target, type) => postTask(DOM_SOURCE, () => fire(target, type));
    const mediaSourceBuffered = source => {
      const state = sourceState(source);
      const ended = state.readyState === 'ended';
      let result = null;
      for (const buffer of state.active) {
        const ranges = pairs(N.mediaSourceBuffered(bufferState(buffer).id, ended));
        result = result === null ? ranges : intersect(result, ranges);
      }
      return result ?? [];
    };
    const attachSource = (source, element) => {
      const state = sourceState(source);
      state.element = element;
      state.readyState = 'open';
      queueFire(source, 'sourceopen');
    };
    const detachSource = source => {
      const state = sourceState(source);
      state.element = null;
      state.readyState = 'closed';
      state.duration = NaN;
      for (const buffer of state.buffers.splice(0)) {
        const b = bufferState(buffer);
        b.removed = true;
        N.mediaSourceFree(b.id);
      }
      state.active.length = 0;
      refreshList(state.list); refreshList(state.activeList);
      state.metadata = false;
      queueFire(state.list, 'removesourcebuffer');
      queueFire(source, 'sourceclose');
    };
    // All source buffers have their initialization segment: the element has metadata.
    const checkMetadata = source => {
      const state = sourceState(source);
      if (state.metadata || !state.buffers.length || !state.buffers.every(b => bufferState(b).initialized)) return;
      state.metadata = true;
      const element = state.element;
      if (!element) return;
      const media = stateOf(element);
      const ids = state.buffers.map(b => bufferState(b).id).join(',');
      try {
        media.player = N.mediaPlayerSource(handleOf(element), ids);
      } catch (error) {
        media.error = new MediaError(MediaError, 4, String(error.message));
        queue(element, 'error');
        return;
      }
      applyVolume(element, media);
      if (media.playbackRate !== 1) N.mediaPlayerRate(media.player, media.playbackRate);
      if (media.startPosition > 0) N.mediaPlayerSeek(media.player, media.startPosition);
    };
    const changeDuration = (source, duration) => {
      const state = sourceState(source);
      if (state.duration === duration || (Number.isNaN(state.duration) && Number.isNaN(duration))) return;
      state.duration = duration;
      if (state.element && stateOf(state.element).readyState > HAVE_NOTHING) queue(state.element, 'durationchange');
    };

    // Indexed access is own properties, refreshed when the list changes.
    const listItems = new WeakMap();
    const refreshList = list => {
      const items = listItems.get(list);
      for (const key of Object.getOwnPropertyNames(list)) if (/^[0-9]+$/.test(key)) delete list[key];
      items.forEach((item, index) => Object.defineProperty(list, index, {value: item, enumerable: true, configurable: true}));
    };
    class SourceBufferList extends EventTarget {
      constructor(token, items) {
        if (token !== SourceBufferList) throw new TypeError('Illegal constructor');
        super();
        listItems.set(this, items);
      }
      get length() { return listItems.get(this).length; }
      *[Symbol.iterator]() { yield* listItems.get(this); }
      get onaddsourcebuffer() { return getEventHandler(this, 'addsourcebuffer'); }
      set onaddsourcebuffer(value) { setEventHandler(this, 'addsourcebuffer', value); }
      get onremovesourcebuffer() { return getEventHandler(this, 'removesourcebuffer'); }
      set onremovesourcebuffer(value) { setEventHandler(this, 'removesourcebuffer', value); }
    }

    class SourceBuffer extends EventTarget {
      constructor(token, source, id, type) {
        if (token !== SourceBuffer) throw new TypeError('Illegal constructor');
        super();
        bufferStates.set(this, {source, id, type, mode: 'segments', updating: false, removed: false,
          initialized: false, timestampOffset: 0, windowStart: 0, windowEnd: Infinity});
      }
      get mode() { return bufferState(this).mode; }
      set mode(value) {
        const state = bufferState(this);
        if (value !== 'segments' && value !== 'sequence') return;
        if (state.removed) throw invalidState('This SourceBuffer has been removed from the parent media source.');
        if (state.updating) throw invalidState('This SourceBuffer is still processing an operation.');
        const source = sourceState(state.source);
        if (source.readyState === 'ended') { source.readyState = 'open'; N.mediaSourceEnded(state.id, false); queueFire(state.source, 'sourceopen'); }
        state.mode = value;
        N.mediaSourceSet(state.id, 'sequence', value === 'sequence');
      }
      get updating() { return bufferState(this).updating; }
      get buffered() {
        const state = bufferState(this);
        if (state.removed) throw invalidState('This SourceBuffer has been removed from the parent media source.');
        return timeRanges(pairs(N.mediaSourceBuffered(state.id, sourceState(state.source).readyState === 'ended')));
      }
      get timestampOffset() {
        const state = bufferState(this);
        return state.mode === 'sequence' ? N.mediaSourceOffset(state.id) : state.timestampOffset;
      }
      set timestampOffset(value) {
        const state = bufferState(this);
        value = Number(value);
        if (!Number.isFinite(value)) throw new TypeError('timestampOffset must be finite');
        if (state.removed) throw invalidState('This SourceBuffer has been removed from the parent media source.');
        if (state.updating) throw invalidState('This SourceBuffer is still processing an operation.');
        state.timestampOffset = value;
        N.mediaSourceSet(state.id, 'offset', value);
      }
      get appendWindowStart() { return bufferState(this).windowStart; }
      set appendWindowStart(value) {
        const state = bufferState(this);
        value = Number(value);
        if (state.removed || state.updating) throw invalidState('The SourceBuffer cannot change its append window now.');
        if (!Number.isFinite(value) || value < 0 || value >= state.windowEnd) throw new TypeError('Invalid appendWindowStart');
        state.windowStart = value;
        N.mediaSourceSet(state.id, 'windowStart', value);
      }
      get appendWindowEnd() { return bufferState(this).windowEnd; }
      set appendWindowEnd(value) {
        const state = bufferState(this);
        value = Number(value);
        if (state.removed || state.updating) throw invalidState('The SourceBuffer cannot change its append window now.');
        if (Number.isNaN(value) || value <= state.windowStart) throw new TypeError('Invalid appendWindowEnd');
        state.windowEnd = value;
        N.mediaSourceSet(state.id, 'windowEnd', value);
      }
      get audioTracks() { return emptyTrackList(); }
      get videoTracks() { return emptyTrackList(); }
      get textTracks() { return emptyTrackList(); }
      appendBuffer(data) {
        const state = bufferState(this);
        let bytes;
        // By brand, not instanceof: buffers from other realms (a worker's
        // message) count too.
        if (isArrayBuffer(data)) bytes = new Uint8Array(data);
        else if (ArrayBuffer.isView(data)) bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
        else throw new TypeError("Failed to execute 'appendBuffer' on 'SourceBuffer': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.");
        if (state.removed) throw invalidState('This SourceBuffer has been removed from the parent media source.');
        if (state.updating) throw invalidState('This SourceBuffer is still processing an \'appendBuffer\' or \'remove\' operation.');
        const source = sourceState(state.source);
        if (source.element && stateOf(source.element).error) throw invalidState('The HTMLMediaElement.error attribute is not null.');
        if (source.readyState === 'ended') {
          source.readyState = 'open';
          for (const b of source.buffers) N.mediaSourceEnded(bufferState(b).id, false);
          queueFire(state.source, 'sourceopen');
        }
        const now = source.element ? stateOf(source.element).position : 0;
        if (!N.mediaSourceEvict(state.id, now, bytes.byteLength)) {
          throw new DOMException("Failed to execute 'appendBuffer' on 'SourceBuffer': The SourceBuffer is full, and cannot free space to append additional buffers.", 'QuotaExceededError');
        }
        // Copied now: the caller may reuse its buffer.
        const copy = bytes.slice();
        state.updating = true;
        queueFire(this, 'updatestart');
        postTask(DOM_SOURCE, () => {
          if (!state.updating) return;
          let result;
          try {
            result = N.mediaSourceAppend(state.id, copy);
          } catch (error) {
            state.updating = false;
            fire(this, 'error');
            fire(this, 'updateend');
            endOfStream(state.source, 'decode');
            return;
          }
          const [kinds, duration, end] = result;
          if (kinds !== null && !state.initialized) {
            state.initialized = true;
            if (Number.isNaN(source.duration)) changeDuration(state.source, duration ?? Infinity);
            checkMetadata(state.source);
          }
          if (end !== null && (Number.isNaN(source.duration) || end > source.duration)) changeDuration(state.source, end);
          state.updating = false;
          fire(this, 'update');
          fire(this, 'updateend');
          });
      }
      abort() {
        const state = bufferState(this);
        if (state.removed) throw invalidState('This SourceBuffer has been removed from the parent media source.');
        if (sourceState(state.source).readyState !== 'open') throw invalidState('The parent media source\'s readyState is not \'open\'.');
        N.mediaSourceAbort(state.id);
        if (state.updating) {
          state.updating = false;
          queueFire(this, 'abort');
          queueFire(this, 'updateend');
        }
        state.windowStart = 0; state.windowEnd = Infinity;
        N.mediaSourceSet(state.id, 'windowStart', 0);
        N.mediaSourceSet(state.id, 'windowEnd', Infinity);
      }
      remove(start, end) {
        const state = bufferState(this);
        start = Number(start); end = Number(end);
        if (state.removed) throw invalidState('This SourceBuffer has been removed from the parent media source.');
        if (state.updating) throw invalidState('This SourceBuffer is still processing an operation.');
        const source = sourceState(state.source);
        if (Number.isNaN(source.duration) || start < 0 || start > source.duration || !(end > start)) {
          throw new TypeError("Failed to execute 'remove' on 'SourceBuffer': The start/end range is invalid.");
        }
        if (source.readyState === 'ended') { source.readyState = 'open'; queueFire(state.source, 'sourceopen'); }
        state.updating = true;
        queueFire(this, 'updatestart');
        postTask(DOM_SOURCE, () => {
          N.mediaSourceRemove(state.id, start, end);
          state.updating = false;
          fire(this, 'update');
          fire(this, 'updateend');
        });
      }
      changeType(type) {
        const state = bufferState(this);
        type = String(type);
        if (type === '') throw new TypeError("Failed to execute 'changeType' on 'SourceBuffer': The type provided is empty.");
        if (state.removed || state.updating) throw invalidState('The SourceBuffer cannot change type now.');
        if (N.mediaCanPlay(type, true) === '') throw new DOMException(`The type provided ('${type}') is not supported.`, 'NotSupportedError');
        const container = t => t.split(';')[0].trim().toLowerCase().split('/')[1];
        if (container(type) !== container(state.type)) throw new DOMException('Changing the container is not supported.', 'NotSupportedError');
        N.mediaSourceAbort(state.id);
        state.type = type;
      }
    }
    for (const type of ['updatestart', 'update', 'updateend', 'error', 'abort']) {
      Object.defineProperty(SourceBuffer.prototype, `on${type}`, {get() { return getEventHandler(this, type); },
        set(value) { setEventHandler(this, type, value); }, enumerable: true, configurable: true});
    }

    const endOfStream = (source, error) => {
      const state = sourceState(source);
      state.readyState = 'ended';
      queueFire(source, 'sourceended');
      if (error === undefined) {
        let highest = 0;
        for (const buffer of state.buffers) {
          const b = bufferState(buffer);
          N.mediaSourceEnded(b.id, true);
          const ranges = pairs(N.mediaSourceBuffered(b.id, false));
          if (ranges.length) highest = Math.max(highest, ranges[ranges.length - 1][1]);
        }
        if (highest > 0 && (Number.isNaN(state.duration) || highest < state.duration || !Number.isFinite(state.duration))) changeDuration(source, highest);
      } else if (state.element) {
        const media = stateOf(state.element);
        const code = error === 'network' ? 2 : 3;
        media.error = new MediaError(MediaError, media.readyState === HAVE_NOTHING ? 4 : code, `MEDIA_ERR: ${error}`);
        stopPlayer(media);
        queue(state.element, 'error');
      }
    };

    class MediaSource extends EventTarget {
      constructor() {
        super();
        const buffers = [], active = [];
        sourceStates.set(this, {readyState: 'closed', duration: NaN, buffers, active, element: null, metadata: false,
          list: new SourceBufferList(SourceBufferList, buffers), activeList: new SourceBufferList(SourceBufferList, active)});
      }
      static isTypeSupported(type) { return N.mediaCanPlay(String(type), true) !== ''; }
      static get canConstructInDedicatedWorker() { return false; }
      get sourceBuffers() { return sourceState(this).list; }
      get activeSourceBuffers() { return sourceState(this).activeList; }
      get readyState() { return sourceState(this).readyState; }
      get duration() { return sourceState(this).duration; }
      set duration(value) {
        const state = sourceState(this);
        value = Number(value);
        if (Number.isNaN(value) || value < 0) throw new TypeError("Failed to set the 'duration' property on 'MediaSource': The value provided is invalid.");
        if (state.readyState !== 'open') throw invalidState("The MediaSource's readyState is not 'open'.");
        if (state.buffers.some(b => bufferState(b).updating)) throw invalidState('A SourceBuffer is still updating.');
        changeDuration(this, value);
      }
      get handle() { throw new DOMException('MediaSource handles are only available in workers', 'NotSupportedError'); }
      addSourceBuffer(type) {
        const state = sourceState(this);
        type = String(type);
        if (type === '') throw new TypeError("Failed to execute 'addSourceBuffer' on 'MediaSource': The type provided is empty.");
        if (N.mediaCanPlay(type, true) === '') throw new DOMException(`Failed to execute 'addSourceBuffer' on 'MediaSource': The type provided ('${type}') is unsupported.`, 'NotSupportedError');
        if (state.readyState !== 'open') throw invalidState("The MediaSource's readyState is not 'open'.");
        if (state.buffers.length >= 4) throw new DOMException('This MediaSource has reached the limit of SourceBuffer objects it can handle.', 'QuotaExceededError');
        const buffer = new SourceBuffer(SourceBuffer, this, N.mediaSourceNew(type), type);
        state.buffers.push(buffer);
        state.active.push(buffer);
        refreshList(state.list); refreshList(state.activeList);
        queueFire(state.list, 'addsourcebuffer');
        queueFire(state.activeList, 'addsourcebuffer');
        return buffer;
      }
      removeSourceBuffer(buffer) {
        const state = sourceState(this);
        const index = state.buffers.indexOf(buffer);
        if (index < 0) throw new DOMException('The SourceBuffer provided is not contained in this MediaSource.', 'NotFoundError');
        const b = bufferState(buffer);
        if (b.updating) { b.updating = false; queueFire(buffer, 'abort'); queueFire(buffer, 'updateend'); }
        b.removed = true;
        state.buffers.splice(index, 1);
        const at = state.active.indexOf(buffer);
        if (at >= 0) state.active.splice(at, 1);
        N.mediaSourceFree(b.id);
        refreshList(state.list); refreshList(state.activeList);
        queueFire(state.list, 'removesourcebuffer');
      }
      endOfStream(error = undefined) {
        const state = sourceState(this);
        if (error !== undefined && error !== 'network' && error !== 'decode') throw new TypeError(`The provided value '${error}' is not a valid enum value of type EndOfStreamError.`);
        if (state.readyState !== 'open') throw invalidState("The MediaSource's readyState is not 'open'.");
        if (state.buffers.some(b => bufferState(b).updating)) throw invalidState('A SourceBuffer is still updating.');
        endOfStream(this, error);
      }
      setLiveSeekableRange(start, end) {
        if (sourceState(this).readyState !== 'open') throw invalidState("The MediaSource's readyState is not 'open'.");
      }
      clearLiveSeekableRange() {
        if (sourceState(this).readyState !== 'open') throw invalidState("The MediaSource's readyState is not 'open'.");
      }
    }
    for (const type of ['sourceopen', 'sourceended', 'sourceclose']) {
      Object.defineProperty(MediaSource.prototype, `on${type}`, {get() { return getEventHandler(this, type); },
        set(value) { setEventHandler(this, type, value); }, enumerable: true, configurable: true});
    }

    // blob: URLs for MediaSource objects.
    const blobObjectURL = URL.createObjectURL, revokeBlobURL = URL.revokeObjectURL;
    let mediaUrls = 0;
    Object.defineProperties(URL, {
      createObjectURL: {value: function createObjectURL(object) {
        if (sourceStates.has(object)) {
          const url = `blob:${globalThis.location?.origin ?? 'null'}/${globalThis.crypto?.randomUUID?.() ?? `media-${++mediaUrls}`}`;
          let urls = K.stores.get('mediaSource');
          if (urls === undefined) K.stores.set('mediaSource', urls = new Map());
          urls.set(url, object);
          (realm.blobURLs ??= new Set()).add(url);
          return url;
        }
        return Reflect.apply(blobObjectURL, this, arguments);
      }, writable: true, enumerable: true, configurable: true},
      revokeObjectURL: {value: function revokeObjectURL(url) {
        K.stores.get('mediaSource')?.delete(String(url));
        return Reflect.apply(revokeBlobURL, this, arguments);
      }, writable: true, enumerable: true, configurable: true},
    });

    for (const constructor of [TimeRanges, MediaError, VideoPlaybackQuality, SourceBufferList, SourceBuffer, MediaSource]) {
      for (const object of [constructor, constructor.prototype]) {
        for (const key of Object.getOwnPropertyNames(object)) {
          if (key === 'constructor' || key === 'prototype' || key === 'length' || key === 'name') continue;
          Object.defineProperty(object, key, {enumerable: true});
        }
      }
      Object.defineProperty(constructor.prototype, Symbol.toStringTag, {value: constructor.name, configurable: true});
    }
    Object.assign(globalThis, {TimeRanges, MediaError, VideoPlaybackQuality, SourceBufferList, SourceBuffer, MediaSource});
  }
