'use strict'

// One selected tab. Playback events drive state. Pixel access is gated below.
;(() => {
  if (window.__AIRI_BRIDGE_CONTENT_LOADED__) return
  window.__AIRI_BRIDGE_CONTENT_LOADED__ = true
  const {FrameProvider} = globalThis.AiriFrames
  const {isYoutube,MediaSourceTracker} = globalThis.AiriMedia
  const youtube = isYoutube(new URL(location.href))
  const tracker = new MediaSourceTracker()
  const provider = new FrameProvider()
  const CAPTION_DEBOUNCE_MS = 350
  const FRAME_INTERVAL_MS = 1000
  let active = false, videoEl = null, frameTimer, heartbeatTimer, captionObserver, captionDebounceTimer
  let lastCaptionRaw = '', lastCaptionSent = '', lastChatSentMs = 0
  const seenChatIds = new Set()
  let lastVodIndexedId = '', indexTries = 0, nextIndexAt = 0
  let frameEpoch = 0, videoId = '', shareId = '', mode = 'auto', binary = false, cropAllowed = false
  let autoScenes=false, restricted=false, reviewing=false
  const sampling = () => !live && autoScenes && !restricted
  const interval = () => live ? FRAME_INTERVAL_MS : 500
  let live = false, busy = false, protectedVideo = false, buffering = false
  let frameTask = null, lastAttempt = -Infinity, lastPresented = -Infinity
  let lastPosition = null, currentChapter = '', lastCue = '', scheduled = false
  let lastSource = null, currentState = null
  const requests = new Set()
  const pending = []
  let captureReservation = false
  const events = ['play','playing','pause','seeking','seeked','ratechange','loadedmetadata',
    'loadeddata','durationchange','emptied','waiting','ended','encrypted','enterpictureinpicture','leavepictureinpicture']

  function safeSend(msg) {
    try {
      chrome.runtime.sendMessage({...msg,shareId}).catch(() => {})
    } catch {}
  }

  function send(packet) {
    safeSend({target:'background',packet:{videoId,frameEpoch,...packet}})
  }

  function isWatchableUrl(href = location.href) {
    try {
      const u = new URL(href)
      if (!['http:','https:'].includes(u.protocol)) return false
      if (!youtube) {
        // Check sensitive routes before stripping paths and query parameters.
        return !/\/(?:checkout|payment|billing\/pay|signin|sign-in|login|reset-password|nidlogin|pay)(?:\/|$)/i.test(u.pathname)
      }
      return u.pathname === '/watch' || /^\/(shorts|live|embed)\//.test(u.pathname)
    } catch { return false }
  }

  function detectYouTubeAd() {
    const player = document.querySelector('.html5-video-player')
    if (player && (player.classList.contains('ad-showing') || player.classList.contains('ad-interrupting'))) {
      return true
    }
    return [...document.querySelectorAll('.ytp-ad-player-overlay, .ytp-ad-player-overlay-layout, .ytp-ad-simple-ad-badge')]
      .some(el => el.getClientRects().length && getComputedStyle(el).visibility !== 'hidden')
  }

  function readTitle() {
    if (!youtube) return navigator.mediaSession?.metadata?.title || document.title || location.hostname
    const h1 =
      document.querySelector('h1.ytd-watch-metadata yt-formatted-string') ||
      document.querySelector('ytd-reel-video-renderer[is-active] h2') ||
      document.querySelector('h1.title')
    const raw = (h1?.textContent || document.title || '').replace(/\s+/g, ' ').trim()
    return raw.replace(/^\(\d+\)\s*/, '').replace(/\s*[-–—]\s*YouTube\s*$/i, '').trim()
  }

  function readChannel() {
    if (!youtube) return navigator.mediaSession?.metadata?.artist || ''
    const ch =
      document.querySelector('#owner #channel-name a') ||
      document.querySelector('ytd-channel-name a') ||
      document.querySelector('ytd-reel-video-renderer[is-active] ytd-channel-name a')
    return (ch?.textContent || '').replace(/\s+/g, ' ').trim()
  }

  function findPrimaryVideo() {
    if (!youtube) return tracker.find(document, Date.now())
    const shorts = location.pathname.startsWith('/shorts/')
    const player = shorts ? document.querySelector('ytd-reel-video-renderer[is-active]')
      : document.querySelector('#movie_player')
    const pool = player ? Array.from(player.querySelectorAll('video')) :
      shorts ? [] : Array.from(document.querySelectorAll('video.html5-main-video'))
    let best = null, score = -1
    for (const v of pool) {
      if (!v.isConnected || v.closest('ytd-video-preview, ytd-moving-thumbnail-renderer') ||
          (!shorts && v.closest('ytd-reel-video-renderer'))) continue
      const box = v.getBoundingClientRect()
      const style = getComputedStyle(v)
      if (v !== document.pictureInPictureElement &&
          (box.width <= 0 || box.height <= 0 || style.visibility === 'hidden' || style.display === 'none')) continue
      const s = (v.readyState >= 2 ? 4 : 0) + (!v.paused && !v.ended ? 2 : 0) +
        (v.classList.contains('html5-main-video') ? 1 : 0)
      if (s > score) { score = s; best = v }
    }
    return best
  }

  function invalidate() {
    frameEpoch++
    pending.splice(0)
    captureReservation = false
    provider.reset()
    restricted = false
    lastAttempt = lastPresented = -Infinity
    lastPosition = null
    lastCaptionRaw = lastCaptionSent = lastCue = currentChapter = ''
    clearTimeout(captionDebounceTimer)
    if (frameTask !== null) videoEl?.cancelVideoFrameCallback?.(frameTask)
    frameTask = null
  }

  function attach(next) {
    if (videoEl === next) return
    invalidate()
    if (videoEl) {
      for (const e of events) videoEl.removeEventListener(e, pushMediaState)
      for (const t of Array.from(videoEl.textTracks || [])) t.removeEventListener('cuechange',onCue)
      videoEl.textTracks?.removeEventListener('addtrack',watchTracks)
    }
    videoEl = next
    buffering = false
    if (!next) return
    for (const e of events) next.addEventListener(e, pushMediaState, {passive:true})
    next.textTracks?.addEventListener('addtrack',watchTracks)
    watchTracks()
  }

  function watchTracks() {
    for (const t of Array.from(videoEl?.textTracks || [])) t.addEventListener('cuechange',onCue)
  }

  function onCue() {
    if (reviewing || !active || !videoEl || videoEl.seeking || !currentState?.playerReady || currentState.isAd || protectedVideo || !sameSource()) return
    const cue = tracker.activeText(videoEl)
    if (cue.chapter !== currentChapter) {
      currentChapter = cue.chapter
      send({...currentState,chapter:cue.chapter,positionMs:Math.round(videoEl.currentTime*1000),seeked:false})
    }
    const key = cue.start + '/' + cue.text
    if (cue.text && key !== lastCue && !(youtube && readCaptionText())) {
      lastCue = key
      send({type:'caption_or_chat',kind:'caption',text:cue.text,mediaPosMs:cue.start,wallMs:Date.now()})
    }
  }

  function sameSource() {
    return videoEl?.isConnected && lastSource === (videoEl.srcObject || videoEl.currentSrc || videoEl) &&
      (!youtube || extractVideoId() === videoId)
  }

  function pushMediaState(event) {
    if (!active || reviewing) return
    const v = isWatchableUrl() ? findPrimaryVideo() : null
    attach(v)
    if (event?.type === 'encrypted' && v) tracker.blocked.add(v)
    if (event?.type === 'waiting') buffering = true
    if (['playing','loadeddata','seeked'].includes(event?.type)) buffering = false
    const ready = !!(v && v.readyState >= 1 && Number.isFinite(v.currentTime))
    const ytId = youtube ? extractVideoId() : ''
    const id = ready && (!youtube || ytId) ? tracker.identify(v,ytId) : ''
    const isAd = !!(youtube && detectYouTubeAd())
    const badge = youtube && v?.closest('.html5-video-player')?.querySelector('.ytp-live-badge')
    const broadcast = !!(id && tracker.live(v,mode,
      badge && badge.getClientRects().length && getComputedStyle(badge).visibility !== 'hidden', Date.now()))
    const source = v && (v.srcObject || v.currentSrc || v)
    const blocked = !!(v && (v.mediaKeys || tracker.blocked.has(v)))
    if (videoId !== id || source !== lastSource || live !== broadcast || blocked !== protectedVideo ||
        isAd !== currentState?.isAd || ['seeking','seeked','emptied'].includes(event?.type)) {
      invalidate()
      if (id !== videoId) {
        lastVodIndexedId = ''
        indexTries = nextIndexAt = 0
        seenChatIds.clear()
      }
    }
    videoId = id
    lastSource = source
    live = broadcast
    protectedVideo = blocked
    const playerReady = !!(id && isWatchableUrl() && !blocked)
    currentState = {
      type:'media_state', site:youtube?'youtube':'web', videoId, frameEpoch, shareId,
      url:youtube ? location.origin+location.pathname+(location.pathname==='/watch'?'?v='+ytId:'') : location.origin+'/',
      title:playerReady ? readTitle().slice(0,240) || location.hostname : '',channel:playerReady ? readChannel().slice(0,120) : '',
      chapter:currentChapter, playerReady, protectedVideo, isLive:live, isAd, adaptiveVod:sampling(),
      paused:!playerReady || v.paused || v.ended || v.seeking || buffering,
      positionMs:ready ? Math.max(0,Math.round(v.currentTime*1000)) : 0,
      durationMs:ready && Number.isFinite(v.duration) ? Math.max(0,Math.round(v.duration*1000)) : 0,
      playbackRate:v?.playbackRate || 1, seeked:event?.type==='seeked',
    }
    send(currentState)
    onCue()
    armFrames()
  }

  function armFrames() {
    if (frameTask !== null || !active || !(live || sampling()) || currentState?.paused || currentState?.isAd ||
        !videoEl?.requestVideoFrameCallback) return
    const epoch = frameEpoch
    frameTask = videoEl.requestVideoFrameCallback((now, metadata) => {
      if (epoch !== frameEpoch) return
      frameTask = null
      lastPresented = performance.now()
      if (lastPresented - lastAttempt >= interval()) void capture(null,metadata)
      armFrames()
    })
  }

  function reject(request, reason) {
    if (request?.requestId) send({type:'frame_error',requestId:request.requestId,reason})
  }

  // Human-approved VOD recheck only. Never redirect to another document,
  // expose a future time or write a transient seek into the live timeline.
  async function recheck(request) {
    const v=videoEl, epoch=frameEpoch, target=request.reviewAtMs/1000
    if (reviewing || busy || live || !v || !sameSource() || v.mediaKeys || protectedVideo ||
        !currentState?.playerReady || currentState.isAd || !Number.isFinite(v.duration) ||
        !Number.isFinite(target) || target<0 || target>v.currentTime || v.seeking ||
        !Array.from({length:v.seekable.length},(_,i)=>v.seekable.start(i)<=target &&
            target<=v.seekable.end(i)).some(Boolean)) {reject(request,'unavailable');drain();return}
    const original=v.currentTime, paused=v.paused, owner=shareId
    const valid=()=>active && v===videoEl && owner===shareId && epoch===frameEpoch && sameSource() && !v.mediaKeys &&
      !protectedVideo && !(youtube && detectYouTubeAd())
    const move=async t=>{
      if (Math.abs(v.currentTime-t)<0.035 && v.readyState>=2) return
      await new Promise((resolve,fail)=>{
        const done=()=>{clearTimeout(timer);v.removeEventListener('seeked',done);resolve()}
        const timer=setTimeout(()=>{v.removeEventListener('seeked',done);fail(new Error('timeout'))},2600)
        v.addEventListener('seeked',done)
        v.currentTime=t
      })
      if (Math.abs(v.currentTime-t)>0.6 || v.readyState<2) throw new Error('stale')
    }
    let packet,reason='unavailable',interrupted=false
    const stop=()=>{interrupted=true}
    reviewing=busy=true
    window.addEventListener('pointerdown',stop,true)
    window.addEventListener('keydown',stop,true)
    try {
      v.pause()
      await move(target)
      if (!valid() || interrupted) throw new Error('stale')
      packet=await new FrameProvider().read(v,{binary})
    } catch(e) {
      reason=e.name==='SecurityError'?'restricted':e.message==='timeout'?'timeout':'unavailable'
    } finally {
      if (valid() && !interrupted) {
        try {await move(original);if (!paused && !interrupted) await v.play()}
        catch {packet=null;reason='restore_failed'}
      } else {packet=null;reason='stale'}
      window.removeEventListener('pointerdown',stop,true)
      window.removeEventListener('keydown',stop,true)
      reviewing=busy=false
      if (packet && valid() && !interrupted) send({...packet,requestId:request.requestId})
      else reject(request,reason)
      if (active)pushMediaState()
      drain()
    }
  }

  function requestStill(request) {
    if (!active || !request.requestId || requests.has(request.requestId)) return
    requests.add(request.requestId)
    if (requests.size > 48) requests.delete(requests.values().next().value)
    if (!sameSource()) pushMediaState()
    if (videoId !== request.videoId || live || (request.frameEpoch != null && request.frameEpoch !== frameEpoch))
      return reject(request,'stale')
    if (pending.length>=2) return reject(request,'busy')
    pending.push({...request,epoch:frameEpoch,deadline:performance.now()+4500})
    pending.sort((a,b)=>Number(b.priority==='user')-Number(a.priority==='user'))
    drain()
  }

  function drain() {
    if(busy || captureReservation || !pending.length) return
    const request=pending.shift()
    if (!active || request.epoch!==frameEpoch || request.videoId!==videoId || performance.now()>request.deadline) {
      reject(request,'stale')
      return drain()
    }
    if (request.reviewAtMs!=null) {
      if (performance.now()>request.deadline-3000) {reject(request,'timeout');drain();return}
      return void recheck(request)
    }
    if (videoEl?.paused || !videoEl?.requestVideoFrameCallback) return void capture(request).finally(drain)
    captureReservation=true
    const epoch = frameEpoch, v = videoEl
    let done = false
    const finish = meta => {
      if (done) return
      done = true
      clearTimeout(timeout)
      if (active && epoch === frameEpoch) {
        captureReservation=false
        if(performance.now()>request.deadline) {reject(request,'timeout');drain();return}
        void capture(request,meta).finally(drain)
      } else reject(request,'stale')
    }
    const id = v.requestVideoFrameCallback((now,meta) => finish(meta))
    const timeout=setTimeout(()=>{ v.cancelVideoFrameCallback?.(id); finish() },300)
  }

  async function capture(request,metadata=null) {
    const adaptive = !request && sampling()
    if (!request && !live && !adaptive) return
    const v=videoEl, epoch=frameEpoch
    const valid=()=>active && isWatchableUrl() && sameSource() && epoch===frameEpoch && currentState?.playerReady &&
      !v.ended && !v.seeking && !v.mediaKeys && !protectedVideo && !currentState.isAd &&
      !(youtube && detectYouTubeAd()) && (request ? !live : (live || sampling()) && !v.paused && !currentState.paused)
    if (!valid() || v.readyState < 2) return reject(request,'unavailable')
    if (busy || (!request && (captureReservation || pending.length))) return reject(request,'busy')
    if (!request) {
      if (lastPosition === v.currentTime) return
      lastPosition = v.currentTime
      lastAttempt = performance.now()
    }
    const requestId = request?.requestId || ''
    busy = true
    try {
      const packet = await provider.read(v,{live:!request && live,adaptive,metadata,binary})
      if (!valid()) return reject(request,'stale')
      if (packet) send({...packet,requestId})
    } catch (err) {
      if (adaptive) {
        // This permission is for direct video pixels only. Never escalate
        // an automatic sample to tab capture on a blocked source.
        if (err.name==='SecurityError' || err.name==='NotAllowedError') {
          restricted=true
          pushMediaState()
        }
        return
      }
      if (err.name !== 'SecurityError' || !cropAllowed || !valid() || v.ownerDocument !== document)
        return reject(request,err.name==='SecurityError'?'restricted':'unavailable')
      // User-approved, visible tab region only. An iframe requires a different
      // coordinate space. Never attempt this for encrypted or offscreen media.
      const r = v.getBoundingClientRect()
      if (r.width < 32 || r.height < 32 || r.left<0 || r.top<0 ||
          r.right>window.innerWidth || r.bottom>window.innerHeight) return reject(request,'outside')
      safeSend({target:'background',tabCropFallback:{videoId,frameEpoch,requestId,
        rect:{x:r.left/window.innerWidth,y:r.top/window.innerHeight,w:r.width/window.innerWidth,h:r.height/window.innerHeight},
        mediaPosMs:Math.round(v.currentTime*1000),wallMs:Date.now()}})
    } finally { busy = false; drain() }
  }

  function extractDeltaCaption(prev, next) {
    if (!prev) return next
    if (next === prev || prev.endsWith(next)) return ''
    if (next.startsWith(prev)) {
      return next.slice(prev.length).trim()
    }
    // Check rolling suffix-prefix overlap (YouTube 2-line captions)
    const maxOverlap = Math.min(prev.length, next.length)
    for (let k = maxOverlap; k >= 4; k -= 1) {
      if (prev.endsWith(next.slice(0, k))) {
        return next.slice(k).trim()
      }
    }
    return next
  }

  function readCaptionText() {
    const segs = Array.from(document.querySelectorAll('.ytp-caption-window-container .ytp-caption-segment'))
    if (!segs.length) return ''
    return segs
      .map(el => (el.textContent || '').replace(/\s+/g, ' ').trim())
      .filter(Boolean)
      .join(' ')
      .trim()
  }

  function pollCaptionsAndChat() {
    if (reviewing || !active || !sameSource() || !currentState?.playerReady || detectYouTubeAd()) return
    const currentText = readCaptionText()
    if (currentText && currentText !== lastCaptionRaw) {
      lastCaptionRaw = currentText
      clearTimeout(captionDebounceTimer)
      captionDebounceTimer = setTimeout(() => {
        if (reviewing || !active || !sameSource() || !currentState?.playerReady || detectYouTubeAd()) return
        const stabilized = readCaptionText()
        if (!stabilized) return
        const delta = extractDeltaCaption(lastCaptionSent, stabilized)
        if (delta && delta.length >= 2) {
          lastCaptionSent = stabilized
          const v = videoEl || findPrimaryVideo()
          const mediaPosMs = v && Number.isFinite(v.currentTime) ? Math.max(0, Math.round(v.currentTime * 1000)) : 0
          safeSend({
            target: 'background',
            packet: {
              type: 'caption_or_chat',videoId,frameEpoch,
              kind: 'caption',
              text: delta,
              mediaPosMs,
              wallMs: Date.now(),
            },
          })
        }
      }, CAPTION_DEBOUNCE_MS)
    }

    // Optional live chat sampler (rate-limited to <=1 msg / 1.5s)
    const now = Date.now()
    if (now - lastChatSentMs >= 1500) {
      try {
        const iframe = document.querySelector('iframe#chatframe')
        const chatDoc = iframe?.contentDocument
        if (chatDoc) {
          const items = chatDoc.querySelectorAll('yt-live-chat-text-message-renderer')
          const last = items[items.length - 1]
          const msgId = last?.id || ''
          if (last && msgId && !seenChatIds.has(msgId)) {
            seenChatIds.add(msgId)
            if (seenChatIds.size > 80) {
              const first = seenChatIds.values().next().value
              seenChatIds.delete(first)
            }
            const author = (last.querySelector('#author-name')?.textContent || '').trim()
            const text = (last.querySelector('#message')?.textContent || '').replace(/\s+/g, ' ').trim()
            if (text.length >= 2) {
              lastChatSentMs = now
              const v = videoEl || findPrimaryVideo()
              const mediaPosMs = v && Number.isFinite(v.currentTime) ? Math.max(0, Math.round(v.currentTime * 1000)) : 0
              safeSend({
                target: 'background',
                packet: {
                  type: 'caption_or_chat',videoId,frameEpoch,
                  kind: 'chat',
                  author: author || undefined,
                  text,
                  mediaPosMs,
                  wallMs: now,
                },
              })
            }
          }
        }
      } catch {}
    }
  }

  function extractVideoId(href = location.href) {
    try {
      const u = new URL(href)
      if (u.searchParams.get('v')) return u.searchParams.get('v')
      const m = u.pathname.match(/^\/(?:shorts|live|embed)\/([^/?#]+)/i)
      return m ? m[1] : ''
    } catch {
      return ''
    }
  }

  function parseChaptersFromText(descText) {
    const out = []
    const re = /^\s*(\d{1,2}:)?(\d{1,2}):(\d{2})\s+(.{2,70})$/gm
    let m
    while ((m = re.exec(descText)) && out.length < 40) {
      const hrs = m[1] ? Number(m[1].replace(':', '')) : 0
      const mins = Number(m[2])
      const secs = Number(m[3])
      const startMs = ((hrs * 60 + mins) * 60 + secs) * 1000
      const title = m[4].replace(/^[-–—·•\s]+/, '').trim()
      if (title) out.push({ startMs, title })
    }
    return out
  }

  function extractCaptionTracksFromText(txt, expectedVid) {
    if (!txt || !txt.includes('"captionTracks"')) return []
    if (expectedVid && !txt.includes(`"videoId":"${expectedVid}"`)) return []
    const m = txt.match(/"captionTracks"\s*:\s*(\[[\s\S]*?\])\s*,\s*"audioTracks"/)
    if (!m) return []
    try {
      const parsed = JSON.parse(m[1])
      return Array.isArray(parsed) ? parsed : []
    } catch {
      return []
    }
  }

  async function readCaptionTracksFromPage(expectedVid) {
    try {
      const pr = window.ytInitialPlayerResponse
      const prVid = pr?.videoDetails?.videoId || ''
      if ((!expectedVid || prVid === expectedVid) && pr?.captions?.playerCaptionsTracklistRenderer?.captionTracks) {
        return pr.captions.playerCaptionsTracklistRenderer.captionTracks
      }
      const scripts = Array.from(document.querySelectorAll('script'))
      for (const sc of scripts) {
        const tracks = extractCaptionTracksFromText(sc.textContent || '', expectedVid)
        if (tracks.length) return tracks
      }
      // SPA navigation fallback: script tags still hold the previous video's JSON after `yt-navigate-finish`!
      if (expectedVid) {
        const htmlResp = await fetch(`https://www.youtube.com/watch?v=${encodeURIComponent(expectedVid)}`, { credentials: 'include' })
        if (htmlResp.ok) {
          const html = await htmlResp.text()
          const tracks = extractCaptionTracksFromText(html, expectedVid)
          if (tracks.length) return tracks
        }
      }
    } catch {}
    return []
  }

  async function sendVodIndexOnce() {
    if (reviewing || !active || !isWatchableUrl() || detectYouTubeAd()) return
    const v = videoEl || findPrimaryVideo()
    if (!v || !currentState?.playerReady || live || !sameSource() || Date.now()<nextIndexAt) return
    const vid = extractVideoId(location.href)
    if (!vid || vid === lastVodIndexedId) return
    lastVodIndexedId = vid
    const epoch = frameEpoch
    const release = () => { if (lastVodIndexedId === vid) lastVodIndexedId='' }

    const descEl =
      document.querySelector('#description-inline-expander yt-attributed-string') ||
      document.querySelector('ytd-text-inline-expander#description-inline-expander')
    const rawDesc = (descEl?.textContent || '').replace(/\s+\n/g, '\n').trim()
    const description = rawDesc.replace(/\s+/g, ' ').slice(0, 600)
    const chapters = parseChaptersFromText(rawDesc)
    const segments = []

    const tracks = await readCaptionTracksFromPage(vid)
    const pickedTrack =
      tracks.find(t => t.languageCode === 'ko' && t.kind !== 'asr') ||
      tracks.find(t => t.languageCode === 'ko') ||
      tracks[0]
    if (pickedTrack?.baseUrl) {
      try {
        const url = new URL(pickedTrack.baseUrl)
        url.searchParams.set('fmt', 'json3')
        const resp = await fetch(url.toString(), { credentials: 'include' })
        if (resp.ok) {
          const data = await resp.json()
          let totalChars = 0
          for (const ev of data?.events || []) {
            if (!Array.isArray(ev.segs)) continue
            const text = ev.segs.map(s => s.utf8 || '').join('').replace(/\s+/g, ' ').trim()
            if (text.length < 2) continue
            segments.push({ startMs: Number(ev.tStartMs || 0), text: text.slice(0, 180) })
            totalChars += text.length
            if (segments.length >= 8000 || totalChars >= 360000) break
          }
        }
      } catch {}
    }

    if (!active || epoch !== frameEpoch || !sameSource() || detectYouTubeAd() || live) return release()
    if (!segments.length && indexTries < 2) {
      nextIndexAt = Date.now() + (++indexTries * 15000)
      release()
    }
    safeSend({
      target: 'background',
      packet: {
        type: 'vod_index',
        videoId: vid,
        url: currentState.url,
        title: readTitle(),
        channel: readChannel(),
        description,
        chapters,
        segments,
        wallMs: Date.now(),
      },
    })
  }

  function update() {
    if (!active || reviewing) return
    pushMediaState()
    if (youtube) {
      void sendVodIndexOnce()
      pollCaptionsAndChat()
    }
  }

  function pick(event) {
    tracker.choose(event.composedPath?.()[0] || event.target)
    update()
  }

  function startCapture(msg) {
    if (active) stopCapture()
    shareId = msg.shareId || ''
    mode = msg.mode || 'auto'
    autoScenes = msg.adaptiveVod===true
    binary = !!msg.binary
    cropAllowed = !!msg.cropAllowed
    active = true
    tracker.dirty = true
    lastVodIndexedId = ''
    indexTries = nextIndexAt = 0
    requests.clear()
    pushMediaState()
    document.addEventListener?.('pointerdown',pick,true)
    setTimeout(() => { if (active && youtube) void sendVodIndexOnce() },1200)
    captionObserver = new MutationObserver(records => {
      if (!active || scheduled) return
      if (!youtube && !records.some(r=>[...r.addedNodes,...r.removedNodes].some(n=>
        n.nodeType===1 && (n.matches('video,iframe,source') || n.querySelector('video,iframe') || n.shadowRoot)))) return
      scheduled = true
      setTimeout(()=>{
        scheduled=false
        if (!active) return
        if (youtube) pollCaptionsAndChat()
        else tracker.dirty = true
        if (!youtube || !sameSource()) pushMediaState()
      },100)
    })
    captionObserver.observe(document.body,{childList:true,subtree:true,characterData:youtube})
    frameTimer=setInterval(()=>{
      if (!active) return
      if (!sameSource() || !videoEl?.requestVideoFrameCallback ||
          (live && performance.now()-lastPresented>1800)) pushMediaState()
      if ((live || sampling()) && performance.now()-lastPresented>1800 && performance.now()-lastAttempt>=interval())
        void capture(null)
    },FRAME_INTERVAL_MS)
    heartbeatTimer=setInterval(update,3000)
  }

  function stopCapture() {
    active = false
    clearInterval(frameTimer)
    clearInterval(heartbeatTimer)
    clearTimeout(captionDebounceTimer)
    captionObserver?.disconnect()
    document.removeEventListener?.('pointerdown',pick,true)
    attach(null)
    currentState = null
    live = false
  }

  window.addEventListener('yt-navigate-finish',update)
  window.addEventListener('pageshow',update)
  chrome.runtime.onMessage.addListener((msg,_sender,sendResponse)=>{
    if (msg?.command==='start_capture') {
      startCapture(msg)
      sendResponse({ok:true,state:currentState})
    } else if (msg?.command==='vod_policy' && active && msg.shareId===shareId) {
      if(autoScenes!==msg.enabled) {
        autoScenes=msg.enabled===true
        if(!live) invalidate()
        pushMediaState()
      }
      sendResponse({ok:true})
    } else if (msg?.command==='stop_capture') {
      stopCapture()
      sendResponse({ok:true})
    } else if (msg?.command==='request_frame' && active && msg.requestId) {
      requestStill(msg)
      sendResponse({ok:true})
    } else if (msg?.command==='probe_state') {
      sendResponse({ok:true,active,state:currentState})
    } else return false
    return true
  })
})()
