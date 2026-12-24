import test from 'node:test'
import assert from 'node:assert/strict'
import { CompanionSession, WindowClock, insertFeedItem } from '../web/companion-session.mjs'

test('window observation timestamps ignore resetting SMTC and transient duration changes',()=>{
  const clock=new WindowClock()
  const samples=[
    [0,0,0],[117233,117233,0],[122025,2025,0],[126072,6072,60000],
    [130735,130735,0],[135419,419,0],[206710,206710,0],[211116,1116,0],
  ]
  for(const [now,positionMs,durationMs] of samples){
    const packet=clock.sample({active:true,positionMs,durationMs},false,now)
    assert.deepEqual(packet,{useElapsed:true,positionMs:now,durationMs:0})
  }
  const live=(time,playbackStatus)=>clock.sample({active:true,positionMs:200,durationMs:60000,playbackStatus},true,time).positionMs
  assert.equal(live(212000,'paused'),212000)
  assert.equal(live(240000,'playing'),212000)
  assert.equal(live(242000,'playing'),214000)
  clock.reset()
  assert.equal(live(243000,'playing'),0)
})

test('known playback timeline still honors VOD seeks and survives missing SMTC updates',()=>{
  const clock=new WindowClock()
  assert.equal(clock.sample({active:true,positionMs:61500,durationMs:120000},false,1000).positionMs,61500)
  assert.equal(clock.sample({active:false,positionMs:0,durationMs:0},false,2000).positionMs,61500)
  assert.deepEqual(clock.sample({active:true,positionMs:1000,durationMs:120000},false,3000),
    {positionMs:1000,durationMs:120000,useElapsed:false})
})

test('late observations keep capture order within one timeline only',()=>{
  const items=[]
  for(const [epoch,positionMs] of [[1,2150],[1,1250],[2,20],[2,100],[2,35]]) {
    insertFeedItem(items,{epoch,positionMs})
  }
  assert.deepEqual(items.map(i=>i.positionMs),[1250,2150,20,35,100])
})

function opened(live=false) {
  const session=new CompanionSession()
  session.syncMedia({title:'Live sports replay',isLive:live,videoId:'demo',positionMs:15000},1000)
  return session
}
test('VOD metadata changes drive observations even with no captions, clock and visual ticks cannot poll the model',()=>{
  const s=opened()
  assert.equal(s.takeObservation(3000).scope.live,false)
  s.syncMedia({videoId:'demo',positionMs:19000},8000)
  s.ingestVisualTick({sceneCut:true,lastEncodedMs:8000})
  assert.equal(s.takeObservation(9000),null)
  assert.equal(s.ingestCaptionLine({text:'화면을 공유해',kind:'chat'}),false)
  assert.equal(s.takeObservation(10000),null)
  assert.ok(s.ingestCaptionLine({text:'새로운 자막',kind:'caption'}))
  const second=s.takeObservation(11000)
  assert.deepEqual(second.platform.captions,['새로운 자막'])
  assert.equal(second.frame,0)
  assert.equal(s.takeObservation(45000),null)
})
test('a live source requires fresh evidence, and continuous input stays separate from dialogue',()=>{
  const s=opened(true)
  assert.equal(s.takeObservation(2000),null)
  s.ingestVisualTick({sceneCut:true,lastEncodedMs:2000})
  const a=s.takeObservation(2200)
  assert.equal(a.scope.live,true)
  s.prepareRuntimeTurn('계속 설명해줘')
  assert.equal(s.takeObservation(3300),null)
  s.ingestVisualTick({sceneCut:true,lastEncodedMs:4000})
  assert.ok(s.takeObservation(4200))
  assert.ok(s.commitObservation(a,{summary:'숲 위 하늘이 파랗다',input:'live',changes:{},frameIds:[1],seq:2}))
  s.syncMedia({videoId:'other',title:'다른 영상',isLive:false},6000)
  assert.equal(s.commitObservation(a,{summary:'늦은 이전 결과',frameIds:[1]}),false)
})
test('timeline cannot leak a later subtitle, a chapter, or a stale model result after rewind',()=>{
  const s=opened()
  assert.ok(s.ingestVodIndex({videoId:'demo',segments:[{startMs:3000,text:'첫 장면'},{startMs:20000,text:'마지막 장면'}],
    chapters:[{startMs:0,title:'시작'},{startMs:20000,title:'끝'}]}))
  const sample=s.takeObservation(3000)
  assert.deepEqual(sample.platform.captions,['첫 장면'])
  assert.equal(sample.platform.chapter,'시작')
  s.syncMedia({videoId:'demo',positionMs:0},4000)
  s.notePlaybackJump(2)
  assert.equal(s.commitObservation(sample,{summary:'폐기할 결과',frameIds:[]}),false)
  assert.deepEqual(s.prepareRuntimeTurn('스포 없이 첫 부분').platform.captions,[])
})
test('only the human utterance changes when permissions and input state are identical',()=>{
  const s=opened()
  const {cleanUserUtterance:a,...x}=s.prepareRuntimeTurn('지금 새로고침해 줘')
  const {cleanUserUtterance:b,...y}=s.prepareRuntimeTurn('지금 새로고침하지 마')
  assert.notEqual(a,b)
  assert.deepEqual(x,y)
})

test('only actual inspected frames produce labeled visual recollections, never verified state',()=>{
  const session=opened()
  session.rememberInspection([], '결과를 보지 못함')
  assert.equal(session.ledger.events.length,0)
  session.rememberInspection([{evidence:{frameId:9,mediaPosMs:14500,at:2000}}],'바위 위에 새가 있다')
  const event=session.ledger.events.at(-1)
  assert.deepEqual(event.evidence,['frame-9'])
  assert.equal(event.status,'uncertain')
  assert.equal(event.mediaPositionMs,14500)
  assert.equal(session.ledger.stateCard.size,0)
})

test('transport can resume only the same selection, source, thread and playback generation',()=>{
  const s=new CompanionSession()
  const state={title:'example',shareId:'local-session',videoId:'web-one',chapter:'A',isLive:false,positionMs:2000}
  s.syncMedia(state,1000)
  const original=s.current.episodeId
  s.commitTurn('question','answer')
  s.ingestCaptionLine({text:'speech',mediaPosMs:1500})
  s.detachBridge(state.shareId,2000)
  assert.equal(s.current,null)
  assert.equal(s.history.length,0)
  const result=s.syncMedia({...state,positionMs:4000},4000)
  assert.equal(result.switched,false)
  assert.equal(s.current.episodeId,original)
  assert.equal(s.history.length,2)
  assert.equal(s.platform().chapter,'A')
  assert.deepEqual(s.platform().captions,['speech'])
  s.detachBridge(state.shareId,4500)
  s.syncMedia({...state,videoId:'web-two'},4700)
  assert.notEqual(s.current.episodeId,original)
  assert.deepEqual(s.platform().captions,[])
  s.detachBridge(state.shareId,4800)
  assert.ok(s.syncMedia({...state,videoId:'web-two'},46000).switched)
})
