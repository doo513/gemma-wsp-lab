// Event source and bounded UI projection. The Rust runtime owns both model lanes.
import { EventLedger } from './event-ledger.mjs'
import { InterventionPolicy } from './intervention-policy.mjs'

export function formatClock(ms = 0) {
  const s = Math.floor(Math.max(0, ms) / 1000)
  return [Math.floor(s / 60), s % 60].map(n => String(n).padStart(2, '0')).join(':')
}

export function formatLabel() { return '창 · 요청 시 확인' }

const clean = (s, max = 240) => String(s ?? '').replace(/\s+/gu, ' ').trim().slice(0, max)

// A window without a finite duration has no trustworthy media cursor. Do not
// expose its resetting SMTC position between UI ticks and async clock updates.
export class WindowClock {
  constructor() { this.reset() }
  reset() {
    this.last = null
    this.elapsed = 0
    this.playing = false
    this.hasTimeline = null
    this.duration = 0
    this.position = 0
  }
  tick(playing, now=performance.now()) {
    if (this.last !== null && this.playing) this.elapsed += Math.max(0,now-this.last)
    this.last = now
    this.playing = playing
    return Math.floor(this.elapsed)
  }
  sample(meta, live, now=performance.now()) {
    const playing = !['paused','stopped'].includes(meta.playbackStatus)
    const elapsed = this.tick(playing,now)
    const finite = Number.isFinite(meta.durationMs) && meta.durationMs>0
    // A missing or inconsistent SMTC update must not change clock domains mid-session.
    if (this.hasTimeline===null && (finite || meta.active)) this.hasTimeline = finite
    if (finite) {
      this.duration = meta.durationMs
      this.position = Math.max(0,Math.min(meta.positionMs || 0, this.duration))
    }
    const useElapsed = live || !this.hasTimeline
    return { useElapsed, positionMs:useElapsed ? elapsed : this.position,
      durationMs:useElapsed ? 0 : this.duration }
  }
}

// Responses may arrive after newer audio. Keep each uninterrupted timeline in
// capture order, without reordering across a seek or source switch.
export function insertFeedItem(items, item) {
  let i = items.length
  while (i && items[i-1].epoch===item.epoch && items[i-1].positionMs>item.positionMs) i--
  items.splice(i,0,item)
  if (items.length>48) items.shift()
}

// Parse numeric time notation only. The model chooses the evidence type.
export function timeReferences(text) {
  const found=[]
  for(const match of String(text).matchAll(/(?:^|[^\d:])(?:(\d{1,3}):([0-5]\d)(?::([0-5]\d))?|(\d{1,3})\s*분\s*(\d{1,2})\s*초|(\d{1,5})\s*초)/gu)){
    const [,a,b,c,m,s,t]=match
    let value=a!=null?(c!=null? (+a*60 + +b)*60 + +c : +a*60 + +b):m!=null?+m*60 + +s:+t
    if(t && found.length && value<60 && found[0]>=60000) value+=Math.floor(found[0]/60000)*60
    if(value<=864000) found.push(value*1000)
  }
  return found.slice(0,2)
}

export class CompanionSession {
  constructor() {
    this.ledger = new EventLedger()
    this.policy = new InterventionPolicy()
    this.epoch = 0
    this.endShare()
    this.lastUserTurnAtMs = 0
    this.desktop = null
  }

  resetDialogueHistory() {
    this.history = []
  }

  resetAll() {
    this.ledger.reset()
    this.policy.reset()
    this.endShare()
    this.desktop = null
  }

  endShare() {
    this.current = null
    this.playbackGen = 1
    this.epoch++
    this.beatLog = []
    this.speechArchive = []
    this.index = null
    this.latestFrame = 0
    this.sceneCut = false
    this.audioKind = 'silent'
    this.history = []
    this.lastSample = null
    this.lastSpeech = 0
    this.lastUtteranceAt = 0
    this.lastImageRequest = null
    this.lastRemark = ''
  }

  syncMedia(meta, now = Date.now()) {
    const nextId = clean(meta.videoId)
    const prev = this.current
    const id = nextId || prev?.videoId || ''
    const switched = !prev || id !== prev.videoId ||
      (!id && meta.title && prev.title !== meta.title && meta.active)
    if (switched) {
      this.endShare()
      this.current = { episodeId: 'run-' + crypto.randomUUID(), startedAtMs: now, videoId: id,
        title: clean(meta.title) || '공유 창', positionMs: 0, durationMs: 0, isLive: false }
      this.ledger.resetMediaEpisode({mediaTitle:this.current.title, mediaKey:this.storageKey()})
    }
    const m = this.current
    const prior = m.isLive
    m.title = clean(meta.title) || m.title
    m.artist = clean(meta.artist) || m.artist || ''
    m.positionMs = Math.max(0, Number(meta.positionMs ?? m.positionMs))
    m.durationMs = Math.max(0, Number(meta.durationMs ?? m.durationMs))
    m.playbackStatus = meta.playbackStatus || m.playbackStatus || 'playing'
    // A title, a short duration or a missing transcript is never proof of a live feed.
    m.isLive = meta.isLive === true
    if (!switched && prior !== m.isLive) this.notePlaybackJump(this.playbackGen + 1, 'mode')
    return { switched, episode:m }
  }

  mediaKey() {
    const m=this.current
    return !m ? '' : m.videoId ? 'video:' + m.videoId : 'window:' + m.startedAtMs
  }

  storageKey() {
    return this.current ? this.mediaKey()+'#'+this.current.episodeId : ''
  }

  runtimeScope() {
    const m=this.current
    return { session:this.ledger.sessionId, episode:m?.episodeId || '', mediaKey:this.mediaKey(),
      generation:this.playbackGen, live:Boolean(m?.isLive),
      positionMs:m?.positionMs ?? null,startedMs:m?.startedAtMs || 0 }
  }

  notePlaybackJump(generation) {
    this.playbackGen = generation
    this.epoch++
    this.lastSample = null
    this.latestFrame = 0
    this.speechArchive = []
    this.beatLog = []
    this.history = []
    for (const [k,e] of this.ledger.stateCard) {
      if (e.namespace==='media') this.ledger.stateCard.delete(k)
    }
  }

  ingestVisualTick(tick) {
    if (tick && this.current?.isLive && !tick.captureStale) {
      this.latestFrame = Math.max(this.latestFrame, tick.lastEncodedMs || 0)
      this.sceneCut ||= Boolean(tick.sceneCut)
    }
    return tick || {}
  }

  ingestVodIndex(index) {
    if (!this.current || this.current.isLive || index.videoId !== this.current.videoId) return false
    this.index = { chapters:index.chapters.slice(0,40), segments:index.segments.slice(0,8000).sort((a,b)=>a.startMs-b.startMs) }
    return true
  }

  ingestCaptionLine(line) {
    if (!this.current || line.kind==='chat') return false
    const text = clean(line.text)
    const startMs=Math.max(0,Math.round(line.mediaPosMs ?? this.current.positionMs))
    const prev=this.speechArchive.at(-1)
    if (!text || (text===prev?.text && Math.abs(startMs-prev.startMs)<1200)) return false
    const kind=line.kind==='asr'?'asr':'caption'
    const at=line.wallMs || Date.now()
    this.lastUtteranceAt=Date.now()
    this.speechArchive.push({text,startMs,kind})
    this.ledger.appendEvent({source:kind==='asr'?'media':'browser_dom',eventType:kind,
      appOrUrl:this.storageKey(),mediaPositionMs:startMs,playbackGen:this.playbackGen,
      observedAtMs:at,interpretedAtMs:Date.now(),summary:text,evidence:[kind+'-'+startMs],
      status:kind==='asr'?'uncertain':'observed'})
    if (this.speechArchive.length>180) this.speechArchive.shift()
    return true
  }

  ingestSpeechLines(lines) {
    return lines.reduce((n,line) => n+Number(this.ingestCaptionLine({text:line.text,kind:'asr'})),0)
  }

  platform() {
    const m = this.current
    if (!m) return null
    const pos = m.positionMs
    const visible = s => s.startMs <= pos
    const chapter = this.index?.chapters.filter(visible).at(-1)
    const script = this.index?.segments.filter(s => visible(s) && s.startMs >= pos - 30000).slice(-5) || []
    const spoken = this.speechArchive.filter(s => visible(s) && s.startMs >= pos-30000).slice(-4)
    const captions = [...new Set([...script,...spoken].map(s=>clean(s.text,150)))].slice(-5)
    return { title:m.title, channel:m.artist, clock:formatClock(pos), chapter:clean(chapter?.title,120), captions,
      sources:captions.map(text=>{const line=[...script,...spoken].findLast(s=>clean(s.text,150)===text)
        return [line?.kind||'caption',formatClock(line?.startMs)]}) }
  }

  // VOD admission is driven by actual platform changes. A moving clock cannot request JPEGs.
  takeObservation(now=Date.now()) {
    const m=this.current
    if (!m || m.playbackStatus==='paused' || m.playbackStatus==='stopped') return null
    const platform=this.platform()
    const previous=this.lastSample
    const elapsed=previous ? now-previous.at : Infinity
    const signature=JSON.stringify([platform.title,platform.channel,platform.chapter,platform.captions])
    if (m.isLive) {
      if (!this.latestFrame || this.latestFrame <= (previous?.frame || 0) ||
          now - this.latestFrame > 8000 || elapsed < (this.sceneCut ? 1500 : 5500)) return null
    } else if (signature===previous?.signature || elapsed<4000 || now-m.startedAtMs<1000) return null
    const scope=this.runtimeScope()
    scope.canRequestFrame=!this.lastImageRequest || now-this.lastImageRequest.at>12000
    const sample={scope,platform,epoch:this.epoch,frame:this.latestFrame,at:now,signature,positionMs:m.positionMs}
    this.lastSample=sample
    this.sceneCut=false
    return sample
  }

  commitObservation(sample, result) {
    if (!result || sample.epoch!==this.epoch || !this.current) return false
    if(result.frameRequested)this.lastImageRequest={at:sample.at}
    const text=clean(result.summary)
    if (!text) return false
    const atMs=Date.now()
    const mediaPosMs=result.mediaPosMs ?? sample.positionMs
    const evidence=result.frameIds.map(n=>'frame-'+n)
    if (!evidence.length) evidence.push('platform-'+mediaPosMs)
    const record=this.ledger.appendEvent({persistedId:result.eventId,source:result.input==='platform'?'browser_dom':'media',
      eventType:'observation',appOrUrl:this.storageKey(),summary:text,evidence,
      observedAtMs:sample.at,interpretedAtMs:atMs,mediaPositionMs:mediaPosMs,playbackGen:this.playbackGen})
    if (!record) return false
    this.beatLog.push({atMs,mediaPosMs,text,frameIds:result.frameIds,input:result.input,seq:result.seq,playbackGen:this.playbackGen})
    if (this.beatLog.length>80) this.beatLog.shift()
    const changes = Object.entries(result.changes).map(([key,val])=>({key,val,op:'set',conf:'uncertain'}))
    this.ledger.applyStateDelta(changes,{namespace:'media',trust:'untrusted_media',eventId:record.eventId,
      mediaPosMs,playbackGen:this.playbackGen,evidence,wallMs:atMs,persist:!result.eventId})
    return true
  }

  prepareRuntimeTurn(text, fallback=[]) {
    this.lastUserTurnAtMs=Date.now()
    const source=this.current ? this.history : fallback.filter(m=>!m.run&&!m.proactive)
    const history=source.slice(-8).filter(m=>['user','assistant'].includes(m.role)).map(m=>({
      role:m.role,content:clean(m.content,450)
    }))
    while (history.length && history[0].role!=='user') history.shift()
    const scope={...this.runtimeScope(),timeRefs:timeReferences(text)}
    const desktop=this.desktop
    const work=desktop?.activeTarget ? {title:desktop.documentTitle,errors:desktop.errors?.map(e=>e.summary).slice(0,3)} : null
    return {scope,history,platform:this.platform(),work,cleanUserUtterance:text}
  }

  commitTurn(question,answer) {
    if (question) this.history.push({role:'user',content:question})
    this.history.push({role:'assistant',content:answer})
    if (this.history.length>32) this.history.splice(0,this.history.length-32)
  }

  recordToolOutcome(step) { this.ledger.recordTaskStep(step) }

  rememberInspection(steps, answer) {
    if (!this.current || !Array.isArray(steps) || !clean(answer)) return
    const inspected = steps.filter(s => s.evidence?.frameId && !s.error)
    if (inspected.length !== 1 || steps.length !== 1) return
    const ref = inspected[0].evidence
    this.ledger.appendEvent({
      source:'media', eventType:'visual_interpretation', appOrUrl:this.storageKey(),
      observedAtMs:ref.at, interpretedAtMs:Date.now(), mediaPositionMs:ref.mediaPosMs,
      playbackGen:this.playbackGen, status:'uncertain',
      summary:'[요청 화면의 모델 해석 · 미확인] ' + clean(answer,180),
      evidence:['frame-'+ref.frameId],
    })
  }

  ingestDesktopSnapshot(snap,now) {
    this.desktop=snap
    this.policy.observeDesktopSnapshot(snap,now)
    if (!snap?.activeTarget || snap.isMediaPlaybackUrl) return
    for(const err of snap.errors || []) {
      if (this.ledger.events.slice(-5).some(e=>e.evidence.includes(err.fingerprint))) continue
      this.ledger.appendEvent({source:'desktop_uia',observedAtMs:now,appOrUrl:snap.documentTitle,
        eventType:'error',summary:err.summary,evidence:[err.fingerprint]})
    }
  }
}
