import test from 'node:test'
import assert from 'node:assert/strict'
import { ObservationPolicy } from '../web/observation-policy.mjs'
import { CompanionSession } from '../web/companion-session.mjs'

function watching() {
  const s=new CompanionSession()
  s.syncMedia({videoId:'x',isLive:true,batchedLive:true,playbackStatus:'playing',
    playbackGen:1,frameEpoch:4,connectionSeq:7,shareId:'share',positionMs:8000},1000)
  return s
}
const add=(s,frameId,when,extra={})=>s.ingestScene({videoId:'x',live:true,frameEpoch:4,playbackGen:1,
  connectionSeq:7,frameId,mediaPosMs:when,capturedAt:when,...extra},when)

test('observer speech timestamps come from audio, independent of the last frame',()=>{
  const s=watching()
  assert.ok(s.ingestCaptionLine({text:'one',kind:'asr',mediaPosMs:1000,endMs:2000,wallMs:3000}))
  const a=s.takeObservation(3100)
  assert.equal(a.scope.speechOnly,true)
  assert.deepEqual(a.platform.cuePositions,[1000])
  assert.deepEqual(a.platform.cueEnds,[2000])
  assert.equal(s.ledger.events[0].captureMeta.basis,'audio')
  assert.equal(a.batch.length,0)
  assert.deepEqual(a.platform.domDelta,{})
  assert.ok(add(s,1,3300))
  s.commitObservation(a,{entries:[],speechExpected:true,speechRecorded:true,inputTokens:100})
  const b=s.takeObservation(3600)
  assert.equal(b.scope.speechOnly,false)
  assert.deepEqual(b.scope.sceneIds,[1])
  assert.equal(b.platform.freshFrom,b.platform.captions.length)
  assert.equal(b.scope.observerTokens,100)
})

test('a visual call cannot acknowledge pending speech or consume its retry',()=>{
  const s=watching()
  s.ingestCaptionLine({text:'one',kind:'caption',mediaPosMs:7900,wallMs:2000})
  assert.ok(add(s,1,2300,{sceneCut:true}))
  const a=s.takeObservation(2301)
  assert.equal(a.lane,'visual')
  assert.equal(a.cueKeys.length,0)
  const id=s.speechArchive[0].id
  s.commitObservation(a,{entries:[]})
  assert.equal(s.committedCues.has(id),false)
  const b=s.takeObservation(2600)
  assert.deepEqual(b.cueKeys,[id])
  s.failObservation(b,2800)
  const retry=s.takeObservation(9100)
  assert.deepEqual(retry.cueKeys,[id])
  s.failObservation(retry,9101)
  assert.equal(s.ledger.events.filter(e=>e.captureMeta?.channel==='speech_summary'&&e.eventType==='gap').length,1)
  assert.equal(s.takeObservation(19000),null)
})

test('load ages out of the minute budget without thinning a transient and its preceding state',()=>{
  const policy=new ObservationPolicy()
  const frames=[1,2,3,4].map(i=>({frameId:i,capturedAt:i*1000,sceneCut:i===3}))
  policy.record({dispatched:1000},{inputTokens:16000,frameIds:[1,2,3,4]})
  assert.equal(policy.budget(1200,true).used,16000)
  assert.deepEqual(policy.select(frames,3,true).map(v=>v.frameId),[2,3,4])
  assert.equal(policy.budget(61000,true).used,0)
  assert.deepEqual(policy.select(frames,0,false),frames)
  assert.deepEqual(policy.select(frames.map(x=>({...x,sceneCut:false})),4,true).map(x=>x.frameId),[4])
})

test('overdue speech and visual work alternate while replies are busy',()=>{
  const policy=new ObservationPolicy()
  const x={now:8000,speech:5,visual:true,ageMs:3600,oldestMs:7600,busy:true,cut:true,full:true}
  policy.lastKind='visual'
  assert.equal(policy.choose(x),'speech')
  policy.lastKind='speech'
  assert.equal(policy.choose(x),'visual')
  assert.equal(policy.choose({...x,visual:false}),'speech')
  assert.equal(policy.choose({...x,ageMs:6800}),'visual')
})
