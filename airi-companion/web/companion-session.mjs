// Event source and bounded UI projection. The Rust runtime owns both model lanes.
import { ObservationPolicy } from './observation-policy.mjs'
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
    // An isolated duration has no absolute anchor. The model may bind last_seconds.
    if(t && !found.length) continue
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

  // A transient socket loss is not an instruction to start a new watch.
  // While detached there is no active media context for questions or captures.
  detachBridge(shareId, now=Date.now()) {
    const saved = this.current && shareId && this.current.shareId===shareId ? {
      shareId, until:now+20000, current:this.current, generation:this.playbackGen,
      session:this.ledger.sessionId, history:this.history, index:this.index,
      beatLog:this.beatLog, speech:this.speechArchive, delivered:this.committedCues, lastImage:this.lastImageRequest,
    } : null
    const prior=this.detached
    this.endShare()
    this.detached=saved || (shareId && prior?.shareId===shareId ? prior : null)
  }

  endShare() {
    this.detached = null
    this.current = null
    this.playbackGen = 1
    this.epoch++
    this.beatLog = []
    this.speechArchive = []
    this.index = null
    this.indexedThrough = -1
    this.stillRepeats = 0
    this.lastVisualHint = null
    this.latestFrame = 0
    this.sceneCut = false
    this.scenes = []
    this.priorScene = null
    this.domSnapshot = null
    this.skipped = 0
    this.latencies = []
    this.observer = new ObservationPolicy()
    this.audioKind = 'silent'
    this.history = []
    this.lastSample = null
    this.committedCues = new Set()
    this.lastSpeech = 0
    this.lastUtteranceAt = 0
    this.lastImageRequest = null
    this.lastRemark = ''
  }

  syncMedia(meta, now = Date.now()) {
    const nextId = clean(meta.videoId)
    const cached = this.detached
    this.detached=null
    if (cached && meta.shareId===cached.shareId && nextId===cached.current.videoId &&
        this.ledger.sessionId===cached.session && now<cached.until &&
        cached.current.isLive===meta.isLive &&
        (!meta.playbackGen || meta.playbackGen===cached.generation)) {
      this.current=cached.current
      this.playbackGen=cached.generation
      this.history=cached.history
      this.index=cached.index
      this.beatLog=cached.beatLog
      this.speechArchive=cached.speech
      this.committedCues=cached.delivered
      this.lastImageRequest=cached.lastImage
    }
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
    if (m.frameEpoch!==meta.frameEpoch || m.connectionSeq!==meta.connectionSeq ||
        m.isLive!==!!meta.isLive || m.adaptiveVod!==!!(meta.adaptiveVod && !meta.isLive)) {
      this.domSnapshot=null
      this.skipped=0
      this.lastSample=null
      this.observer.lastVisual=null
      this.scenes=[]
      this.priorScene=null
    }
    if (meta.playbackStatus==='paused' || meta.playbackStatus==='stopped') {
      this.scenes=[]
      this.priorScene=null
    }
    m.frameEpoch=meta.frameEpoch
    m.connectionSeq=meta.connectionSeq
    m.batchedLive=!!meta.batchedLive
    m.adaptiveVod=!!meta.adaptiveVod && !meta.isLive
    m.shareId=meta.shareId || ''
    m.chapter=meta.chapter==null ? m.chapter||'' : clean(meta.chapter,120)
    const prior = m.isLive
    const generation=Number.isSafeInteger(meta.playbackGen) && meta.playbackGen>0 ? meta.playbackGen : null
    m.title = meta.title==null || switched ? clean(meta.title)||m.title : clean(meta.title)
    m.artist = meta.artist==null ? m.artist||'' : clean(meta.artist)
    m.positionMs = Math.max(0, Number(meta.positionMs ?? m.positionMs))
    m.durationMs = Math.max(0, Number(meta.durationMs ?? m.durationMs))
    m.sampledAtMs=meta.sampledAtMs||now
    m.positionAnchor=m.positionMs
    m.rate=meta.playbackRate||1
    m.playbackStatus = meta.playbackStatus || m.playbackStatus || 'playing'
    // A title, a short duration or a missing transcript is never proof of a live feed.
    m.isLive = meta.isLive === true
    // The generation belongs to the player, not the conversation.
    if (switched) {
      this.playbackGen=generation || 1
      m.visibleFrom=m.shareId ? m.positionMs : 0
    } else if (prior !== m.isLive || (generation && generation!==this.playbackGen)) {
      this.notePlaybackJump(generation || this.playbackGen+1)
    }
    m.playbackGen=this.playbackGen
    if (m.playbackStatus==='playing') this.publishIndex(m.positionMs)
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
      positionMs:m?.positionMs ?? null,startedMs:m?.startedAtMs || 0,
      sceneConnection:m?.connectionSeq || 0,sceneEpoch:m?.frameEpoch || 0 }
  }

  notePlaybackJump(generation) {
    this.playbackGen = generation
    if(this.current) {
      this.current.playbackGen=generation
      this.current.visibleFrom=this.current.positionMs
    }
    this.indexedThrough=-1
    this.lastImageRequest=null
    this.stillRepeats=0
    this.lastVisualHint=null
    this.epoch++
    this.lastSample = null
    this.committedCues = new Set()
    this.latestFrame = 0
    this.sceneCut = false
    this.scenes = []
    this.priorScene = null
    this.domSnapshot = null
    this.skipped = 0
    this.latencies = []
    this.observer = new ObservationPolicy()
    this.speechArchive = []
    this.beatLog = []
    this.history = []
    for (const [k,e] of this.ledger.stateCard) {
      if (e.namespace==='media') this.ledger.stateCard.delete(k)
    }
  }

  refreshClock(now=Date.now()){
    const m=this.current
    if(!m||m.playbackStatus!=='playing')return
    const elapsed=Math.min(3200,Math.max(0,now-m.sampledAtMs))
    const estimate=m.positionAnchor+Math.floor(elapsed*(m.isLive?1:m.rate))
    m.positionMs=Math.min(m.durationMs||Number.MAX_SAFE_INTEGER,Math.max(m.positionMs,estimate))
  }

  ingestVisualTick(tick) {
    if (tick && this.current?.isLive && !tick.captureStale) {
      this.latestFrame = Math.max(this.latestFrame, tick.lastEncodedMs || 0)
      this.sceneCut ||= Boolean(tick.sceneCut)
      this.lastVisualHint=tick.motion?.kind || null
    }
    return tick || {}
  }

  ingestVodIndex(index) {
    if (!this.current || this.current.isLive || index.videoId !== this.current.videoId) return false
    const segments=(index.segments||[]).filter(s=>Number.isFinite(s.startMs) && s.startMs>=0).slice(0,8000)
    this.index = {description:clean(index.description,500),chapters:(index.chapters||[]).slice(0,40),
      segments:segments.length ? segments.sort((a,b)=>a.startMs-b.startMs) : this.index?.segments||[]}
    this.publishIndex(this.current.positionMs)
    return true
  }

  // Release only cues crossed in this uninterrupted playback window.
  publishIndex(position) {
    const m=this.current, rows=this.index?.segments
    if(!m || m.isLive || !rows?.length || !m.shareId) return
    const floor=Math.max(m.visibleFrom || 0,this.indexedThrough+1,position-10000)
    let l=0,h=rows.length
    while(l<h){const i=(l+h)>>1; if(rows[i].startMs<floor)l=i+1;else h=i}
    for(let i=l;i<rows.length && rows[i].startMs<=position;i++){
      const cue=rows[i]
      this.ingestCaptionLine({kind:'caption',text:cue.text,mediaPosMs:cue.startMs,endMs:cue.endMs,final:true,fromIndex:true})
    }
    this.indexedThrough=Math.max(this.indexedThrough,position)
  }

  ingestCaptionLine(line) {
    if (!this.current || line.kind==='chat') return false
    const text = clean(line.text)
    const startMs=Math.max(0,Math.round(line.mediaPosMs ?? this.current.positionMs))
    const kind=line.kind==='asr'?'asr':'caption'
    const prev=this.speechArchive.at(-1)
    if (!text || this.speechArchive.slice(-10).some(s=>s.kind===kind && Math.abs(s.startMs-startMs)<2400 && s.text===text)) return false
    const at=line.wallMs || Date.now()
    this.lastUtteranceAt=Date.now()
    const extendsPrev=kind==='caption' && prev?.kind===kind && prev.id && text.length>prev.text.length &&
      text.startsWith(prev.text) && startMs>=prev.startMs && startMs-prev.startMs<=1800
    const captureMeta={axis:this.current.isLive?'watch':'media',
      basis:line.mediaPosMs==null?'estimated':kind==='asr'?'audio':line.fromIndex||line.endMs!=null?'cue':'player',
      ...(Number.isFinite(line.endMs)?{endMs:line.endMs}:{}),...(typeof line.final==='boolean'?{final:line.final}:{})}
    const corrected=extendsPrev ? this.ledger.correctEvent(prev.id,{summary:text,wallMs:at,captureMeta}) : null
    const record=corrected || this.ledger.appendEvent({source:kind==='asr'?'media':'browser_dom',eventType:kind,
      appOrUrl:this.storageKey(),mediaPositionMs:startMs,playbackGen:this.playbackGen,
      observedAtMs:at,interpretedAtMs:at,summary:text,captureMeta,evidence:[(line.fromIndex?'page_cue':kind)+'-'+startMs],
      status:kind==='asr'?'uncertain':'observed'})
    if(corrected)this.speechArchive.pop()
    this.speechArchive.push({text,endMs:captureMeta.endMs,at:corrected?prev.at:at,startMs:corrected?prev.startMs:startMs,kind,id:record?.eventId,fromIndex:!!line.fromIndex,final:line.final===true})
    if(this.speechArchive.length>180) {
      const old=this.speechArchive.shift()
      if(old.id && !this.committedCues.has(old.id))this.speechGap([old],'expired')
    }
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
    const script = this.index?.segments.filter(s => visible(s) && s.startMs >= Math.max(m.visibleFrom||0,pos - 30000)).slice(-5) || []
    const spoken = this.speechArchive.filter(s => visible(s) && s.startMs >= pos-30000).slice(-4)
    const captions = [...new Set([...script,...spoken].map(s=>clean(s.text,150)))].slice(-5)
    return { title:m.title, channel:m.artist, clock:formatClock(pos), chapter:m.chapter || clean(chapter?.title,120), captions,
      cuePositions:captions.map(text=>[...script,...spoken].findLast(s=>clean(s.text,150)===text)?.startMs ?? null),
      cueTimes:captions.map(text=>spoken.findLast(s=>clean(s.text,150)===text)?.at ?? null),
      cueIds:captions.map(text=>spoken.findLast(s=>clean(s.text,150)===text)?.id || null),
      sources:captions.map(text=>{const line=[...script,...spoken].findLast(s=>clean(s.text,150)===text)
        return [line?.kind||'caption',formatClock(line?.startMs)]}) }
  }

  // Keep both ends and prefer cuts over redundant adjacent samples.
  // This is a bounded queue of IDs. Pixels never enter the webview.
  reduceScenes() {
    const a=this.scenes
    while(a.length>4){
      let index=1, best=Infinity
      for(let i=1;i<a.length-1;i++){
        const weight=(a[i].sceneCut||a[i].selection==='cut'?16000:0)+
          (a[i+1].sceneCut||a[i+1].selection==='cut'?4000:0)+(a[i].regionHint?1200:0)+
          Math.min(a[i].capturedAt-a[i-1].capturedAt,a[i+1].capturedAt-a[i].capturedAt)
        if(weight<best){best=weight;index=i}
      }
      a.splice(index,1)
      this.skipped++
    }
  }

  observationGap(rows,reason) {
    if(!rows?.length || !this.current)return
    const start=rows[0]
    this.ledger.appendEvent({eventType:'gap',status:'gap',source:'media',appOrUrl:this.storageKey(),
      playbackGen:this.playbackGen,mediaPositionMs:start.mediaPosMs,observedAtMs:start.capturedAt,
      summary:'Frame interpretation incomplete ('+rows.length+')',
      captureMeta:{axis:this.current.isLive?'watch':'media',channel:'observation',reason,endMs:rows.at(-1).mediaPosMs}})
  }

  speechGap(cues,reason) {
    if(!cues.length||!this.current)return
    this.ledger.appendEvent({eventType:'gap',status:'gap',source:'media',appOrUrl:this.storageKey(),
      playbackGen:this.playbackGen,mediaPositionMs:cues[0].startMs,observedAtMs:cues[0].at,
      summary:'Speech interpretation incomplete ('+cues.length+')',
      captureMeta:{axis:this.current.isLive?'watch':'media',channel:'speech_summary',reason,endMs:cues.at(-1).startMs}})
  }

  ingestScene(scene,now=Date.now()) {
    const m=this.current
    if(!m || (m.isLive ? scene.live!==true : (!m.adaptiveVod || scene.live)) || m.playbackStatus!=='playing' ||
       scene.videoId!==m.videoId || scene.connectionSeq!==m.connectionSeq ||
       scene.frameEpoch!==m.frameEpoch || scene.playbackGen!==this.playbackGen ||
       !Number.isFinite(scene.mediaPosMs) || !Number.isFinite(scene.capturedAt) ||
       !Number.isSafeInteger(scene.frameId) || scene.frameId<=0 ||
       now-scene.capturedAt>8000 || scene.capturedAt>now+500 ||
       scene.capturedAt+250<m.startedAtMs) return false
    const last=this.scenes.at(-1) || this.priorScene
    if(last && (scene.frameId<=last.frameId || scene.mediaPosMs<last.mediaPosMs)) return false
    this.scenes.push(scene)
    this.reduceScenes()
    // A presented frame is another measured position, even between heartbeats.
    if(scene.mediaPosMs>m.positionMs) {
      m.positionMs=m.positionAnchor=scene.mediaPosMs
      m.sampledAtMs=scene.capturedAt
    }
    return true
  }

  // A moving clock by itself cannot request JPEGs or cause an inference.
  takeObservation(now=Date.now(),busy=false,monotonic=now) {
    const m=this.current
    if (!m || m.playbackStatus==='paused' || m.playbackStatus==='stopped') return null
    const platform=this.platform()
    const previous=this.observer.lastVisual
    // Older indexed cues can outlive the short ASR tail, even without a
    // persistent cue ID. They must not reopen the caption window on every image.
    // Drive the speech journal from committed event IDs, not a sliding
    // text window. A slow image pass must not acknowledge later speech.
    const pending=this.speechArchive.filter(s=>s.id && s.startMs<=m.positionMs && !this.committedCues.has(s.id)).slice(0,5)
    if(pending.length) {
      const before=this.speechArchive[this.speechArchive.indexOf(pending[0])-1]
      const cues=before && before.startMs<=pending[0].startMs && pending[0].startMs-before.startMs<4500 &&
        this.committedCues.has(before.id) ? [before,...pending] : pending
      platform.pendingSpeech=true
      platform.captions=cues.map(s=>s.text)
      platform.cuePositions=cues.map(s=>s.startMs)
      platform.cueEnds=cues.map(s=>s.endMs??null)
      platform.cueTimes=cues.map(s=>s.at)
      platform.cueIds=cues.map(s=>s.id)
      platform.sources=cues.map(s=>[s.kind,formatClock(s.startMs)])
    }
    const cueKeys=platform.cueIds.map((id,i)=>id || JSON.stringify([platform.cuePositions[i],platform.captions[i]]))
    const unseen=cueKeys.findIndex(id=>!this.committedCues.has(id))
    platform.freshFrom=unseen<0?platform.cueIds.length:unseen
    this.observationGap(this.scenes.filter(s=>now-s.capturedAt>8000),'expired')
    this.scenes=this.scenes.filter(s=>now-s.capturedAt<=8000)
    const policy=this.observer
    const {load,used}=policy.budget(monotonic,m.isLive)
    const elapsed=previous ? Math.max(0,monotonic-previous.dispatched) : Infinity
    const dom={title:platform.title,channel:platform.channel||'',chapter:platform.chapter}
    platform.domDelta=Object.fromEntries(Object.entries(dom).filter(([key,val])=>this.domSnapshot?.[key]!==val))
    const signature=JSON.stringify([dom,cueKeys])
    const slow=Math.max(0,...this.latencies)
    const fresh=this.scenes.length>0
    const cut=fresh ? this.scenes.some(f=>f.sceneCut || f.selection==='cut') : this.sceneCut
    const ageMs=fresh?now-this.scenes[0].capturedAt:0
    const full=this.scenes.length>=4
    let visual=false
    if(fresh) {
      const target=busy||slow>4000||load>1?4:3
      const interval=m.isLive ? 3200 : 4200+Math.round(2400*Math.min(1,Math.max(0,(load-0.8)*4)))
      const wait=Math.max(interval,Math.min(5500,slow))
      const repeated=this.scenes.every(f=>f.still) && !Object.keys(platform.domDelta).length
      visual=(!previous || elapsed>=(cut?(busy?2800:1600):wait) || this.scenes.length>=target || ageMs>=4500)
        && !(busy && !cut && !full && ageMs<2600)
        && !(repeated && elapsed<11000 && ageMs<6200)
    } else if(m.isLive && !m.batchedLive) {
      const still=!cut && (this.lastVisualHint==='still'||this.stillRepeats>=2)
      visual=this.latestFrame>(previous?.frame||0) && now-this.latestFrame<=8000 &&
         elapsed>=(cut?1500:still?12000:5500)
    }
    const oldest=pending[0]
    const speechDue=oldest && (m.isLive || now-m.startedAtMs>=1000)
    const oldestMs=oldest ? Math.max(0,now-oldest.at,m.positionMs-oldest.startMs) : 0
    let lane=policy.choose({speech:speechDue?pending.length:0,visual,oldestMs,ageMs,cut,full,busy,
      // Keep the live speech deadline independent of image traffic.
      load:m.isLive?0:load,now:monotonic,final:pending.some(s=>s.final)||!m.isLive&&!fresh})
    if(!lane && !m.isLive && !fresh && !pending.length && now-m.startedAtMs>=1000 &&
       elapsed>=(busy?6000:4000) && signature!==previous?.signature &&
       (Object.keys(platform.domDelta).length || unseen>=0))lane='page'
    if(!lane)return null
    if(lane==='speech' && signature===policy.lastSpeech?.signature)return null
    const batch=lane==='visual' && fresh ? policy.select(this.scenes,load,busy) : []
    const scope=this.runtimeScope()
    scope.speechOnly=lane==='speech'
    scope.sampleMs=now
    scope.afterFrameMs=previous?.frame || 0
    scope.observerBusy=busy || slow>5500
    scope.skippedFrames=0
    scope.observerTokens=used
    if(scope.speechOnly){
      // Never lose page changes to a speech-only pass.
      platform.domDelta={}
    }else if(lane==='visual'){
      platform.freshFrom=platform.cueIds.length
      scope.skippedFrames=this.skipped+this.scenes.length-batch.length
      this.skipped=0
      const anchor=this.beatLog.findLast(e=>e.channel==='visual'&&e.mediaPosMs<=m.positionMs)
      if(anchor && m.positionMs-anchor.mediaPosMs<=15000 && !cut)platform.previousVisual=anchor.text
    }
    if(batch.length){
      const latest=batch.at(-1)
      scope.sceneIds=batch.map(f=>f.frameId)
      scope.regionHint=latest.regionHint || null
      scope.regions=(latest.regions||[]).slice(0,6)
      const prior=batch.at(-2) || this.priorScene
      if(prior && latest.mediaPosMs-prior.mediaPosMs<=6000 && prior.frameEpoch===latest.frameEpoch){
        scope.priorRegions=(prior.regions||[]).slice(0,6)
        scope.priorRegionMs=prior.mediaPosMs
      }
      scope.positionMs=Math.max(scope.positionMs,latest.mediaPosMs)
      this.priorScene=latest
      this.scenes=[]
    }
    scope.canRequestFrame=!m.isLive && !batch.length && !fresh &&
      (!this.lastImageRequest || now-this.lastImageRequest.at>12000) &&
      (!previous?.batch?.length || elapsed>4000)
    const sample={lane,scope,platform,dom,cueKeys:lane==='visual'?[]:cueKeys.slice(platform.freshFrom),dispatched:monotonic,batch:[...batch],epoch:this.epoch,frame:this.latestFrame,at:now,signature,positionMs:m.positionMs}
    this.lastSample=sample
    policy.lastKind=lane
    if(scope.speechOnly)policy.lastSpeech=sample
    else {
      policy.lastVisual=sample
      this.sceneCut=false
    }
    return sample
  }

  sameObservation(sample) {
    const m=this.current
    return m && sample.epoch===this.epoch && sample.scope.generation===this.playbackGen &&
      sample.scope.sceneConnection===(m.connectionSeq||0) && sample.scope.sceneEpoch===(m.frameEpoch||0)
  }

  failObservation(sample,now=Date.now()) {
    if(!this.sameObservation(sample) || this.lastSample!==sample)return
    sample.signature=''
    sample.frame=0
    if(sample.lane==='speech')this.settleCues(sample,true)
    const retry=sample.batch.filter(f=>this.current.playbackStatus==='playing' && !f.retried && now-f.capturedAt<6000)
    this.observationGap(sample.batch.filter(f=>!retry.includes(f)),'not_processed')
    this.scenes=[...retry.map(f=>({...f,retried:true})),...this.scenes]
    this.reduceScenes()
  }

  settleCues(sample,missed) {
    const gaps=[]
    for(const id of sample.cueKeys){
      const cue=missed && this.speechArchive.find(s=>s.id===id)
      if(cue && !cue.summaryRetried){cue.summaryRetried=true;continue}
      if(cue)gaps.push(cue)
      this.committedCues.add(id)
    }
    this.speechGap(gaps,'not_processed')
    if(missed)sample.signature=''
    while(this.committedCues.size>220)this.committedCues.delete(this.committedCues.values().next().value)
  }

  commitObservation(sample, result) {
    if (!result || !this.sameObservation(sample)) return false
    this.observer.record(sample,result)
    if(result.frameRequested)this.lastImageRequest={at:sample.at}
    if(Number.isFinite(result.elapsedMs))this.latencies=[...this.latencies.slice(-7),result.elapsedMs]
    if(!sample.scope.speechOnly)this.domSnapshot=sample.dom
    this.settleCues(sample,result.speechExpected && !result.speechRecorded)
    if(this.lastSample===sample && result.frameAtMs)sample.frame=result.frameAtMs
    const missing=new Set(result.missingFrameIds||[])
    this.observationGap(result.missingFrames||sample.batch.filter(f=>missing.has(f.frameId)),'incomplete')
    if(result.entries?.length===0){ this.stillRepeats++;return true }
    const atMs=Date.now()
    let committed=false
    for(const row of result.entries||[result]){
      const text=clean(row.summary)
      if(!text)continue
      const mediaPosMs=row.mediaPosMs ?? sample.positionMs
      const evidence=row.evidence?.slice()||row.frameIds.map(n=>'frame-'+n)
      if (!evidence.length) evidence.push('platform-'+mediaPosMs)
      const record=this.ledger.appendEvent({persistedId:row.eventId,source:result.input==='platform'?'browser_dom':'media',
        eventType:'observation',appOrUrl:this.storageKey(),summary:text,evidence,status:row.status||'observed',
        observedAtMs:row.observedAtMs??sample.at,interpretedAtMs:atMs,mediaPositionMs:mediaPosMs,playbackGen:this.playbackGen})
      if (!record)continue
      committed=true
      this.stillRepeats=this.beatLog.at(-1)?.text===text ? this.stillRepeats+1 : 0
      this.beatLog.push({atMs,mediaPosMs,text,channel:row.channel,frameIds:row.frameIds,evidenceTimesMs:row.evidenceTimesMs,input:result.input,seq:result.seq,playbackGen:this.playbackGen})
      if (this.beatLog.length>80) this.beatLog.shift()
      const changes=Object.entries(row.changes||{}).map(([key,val])=>({key,val,op:'set',conf:'uncertain'}))
      this.ledger.applyStateDelta(changes,{namespace:'media',trust:'untrusted_media',eventId:record.eventId,
        mediaPosMs,playbackGen:this.playbackGen,evidence,wallMs:atMs,persist:!row.eventId})
    }
    return committed
  }

  prepareRuntimeTurn(text, fallback=[]) {
    this.lastUserTurnAtMs=Date.now()
    const source=this.current ? this.history : fallback.filter(m=>!m.run&&!m.proactive)
    const history=source.slice(-8).filter(m=>['user','assistant'].includes(m.role)).map(m=>({
      role:m.role,content:clean(m.content,450)
    }))
    while (history.length && history[0].role!=='user') history.shift()
    const m=this.current
    const scope={...this.runtimeScope(),timeRefs:timeReferences(text)}
    if(m){
      const seen=this.speechArchive.filter(x=>x.startMs<=m.positionMs)
      scope.page={title:m.title,channel:m.artist,chapter:this.platform().chapter,
        description:this.index?.description || '', playback:m.playbackStatus,
        rate:m.rate, durationMs:m.durationMs, observedFromMs:m.visibleFrom,
        tracks:[...new Set(seen.map(x=>x.kind))], hasIndexedCaptions:!!this.index?.segments.length,
        cueWindowMs:seen.length?[seen[0].startMs,seen.at(-1).startMs]:null,
        chapters:this.index?.chapters.filter(c=>c.startMs<=m.positionMs && c.startMs>=(m.visibleFrom||0)).slice(-12) || []}
    }
    const desktop=this.desktop
    const work=desktop?.activeTarget ? {title:desktop.documentTitle,errors:desktop.errors?.map(e=>e.summary).slice(0,3)} : null
    return {scope,history,platform:this.platform(),work,cleanUserUtterance:text}
  }

  commitTurn(question,answer) {
    if (question) this.history.push({role:'user',content:question})
    this.history.push({role:'assistant',content:answer})
    if (this.history.length>32) this.history.splice(0,this.history.length-32)
  }

  recordToolOutcome(step) { return this.ledger.recordTaskStep(step) }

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
      captureMeta:{axis:this.current.isLive?'watch':'media'},
      evidence:[ref.recordId||'frame-'+ref.frameId],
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
