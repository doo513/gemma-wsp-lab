import {test} from 'node:test'
import assert from 'node:assert/strict'
import {CompanionSession, timeReferences} from '../web/companion-session.mjs'
import {EventLedger} from '../web/event-ledger.mjs'

test('a single duration does not force an absolute seek',()=>{
  assert.deepEqual(timeReferences('최근 30초 동안 무슨 말 했어?'),[])
  assert.deepEqual(timeReferences('30초 안에 정리해 줘'),[])
  assert.deepEqual(timeReferences('00:30은?'),[30000])
  assert.deepEqual(timeReferences('17분 3초~15초'),[1023000,1035000])
})

test('input metadata, zero and revision travel in the same write',()=>{
  const s=new CompanionSession(),written=[]
  s.ledger.reset('chat-active')
  s.ledger.setPersistenceHooks({onEvent:e=>written.push(e)})
  s.syncMedia({videoId:'a',shareId:'tab',isLive:true,positionMs:0,playbackGen:4},1000)
  s.ingestCaptionLine({kind:'caption',text:'한글',mediaPosMs:0,wallMs:1050})
  s.ingestCaptionLine({kind:'caption',text:'한글 문장',mediaPosMs:210,wallMs:1290})
  assert.equal(written[1].captureMeta.replaces,written[0].eventId)
  assert.equal(written[1].captureMeta.axis,'watch')
  assert.equal(written[1].mediaPositionMs,0)
  assert.equal(s.platform().cueTimes[0],1050)
  const first=written[0].eventId
  s.ledger.reset('chat-active')
  assert.notEqual(s.ledger.appendEvent({summary:'record'}).eventId,first)
})

test('tool receipt retains references and the caller id without copying a raw image',()=>{
  const s=new CompanionSession(),writes=[]
  s.ledger.setPersistenceHooks({onEvent:e=>writes.push(e)})
  const step=s.recordToolOutcome({tool:'get_entity_history',turnId:'turn1',callId:'call1',outcome:'partial',result:'event',evidence:['obs-1']})
  assert.equal(step.eventId,writes[0].eventId)
  assert.equal(writes[0].captureMeta.turnId,'turn1')
  assert.equal(writes[0].captureMeta.outcome,'partial')
  assert.deepEqual(writes[0].evidence,['obs-1'])
})

test('an earlier observation does not roll back a later per-field state',()=>{
  const l=new EventLedger()
  function set(mediaPosMs,val){
    return l.applyStateDelta([{key:'lamp.lit',val,op:'set'}],{mediaPosMs,playbackGen:1,namespace:'media'})
  }
  set(16000,'off')
  set(12000,'on')
  assert.equal(l.exportStateCardSnapshot().entries[0].value,'off')
})

test('only successful observations consume cue IDs, originals remain searchable',()=>{
  const s=new CompanionSession()
  s.ledger.reset('chat-recent')
  const meta={videoId:'v',shareId:'share',positionMs:3000,playbackGen:1,playbackStatus:'playing'}
  s.syncMedia(meta,1000)
  s.ingestCaptionLine({kind:'caption',text:'spoken one',mediaPosMs:1800})
  const first=s.takeObservation(5100)
  assert.equal(first.platform.freshFrom,0)
  assert.equal(s.commitObservation(first,{summary:'first',frameIds:[],changes:{}}),true)
  s.ingestCaptionLine({kind:'caption',text:'spoken two',mediaPosMs:2800})
  const second=s.takeObservation(9300)
  assert.equal(second.platform.freshFrom,1)
  assert.equal(s.commitObservation(second,null),false)
  assert.deepEqual(s.platform().captions,['spoken one','spoken two'])
  s.syncMedia({...meta,playbackGen:2},10200)
  assert.equal(s.commitObservation(second,{summary:'stale',frameIds:[],changes:{}}),false)
  assert.equal(s.committedCues.size,0)
})

test('receipt acceptance propagates to callers without serializing a Promise',async()=>{
  const s=new CompanionSession()
  s.ledger.setPersistenceHooks({onEvent:async()=>false})
  const step=s.recordToolOutcome({tool:'query_memory',callId:'foo',outcome:'empty'})
  assert.equal(await step.written,false)
  assert.equal('written' in JSON.parse(JSON.stringify(step)),false)
})
