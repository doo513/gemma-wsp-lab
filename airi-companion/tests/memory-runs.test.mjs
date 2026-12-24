import {test} from 'node:test'
import assert from 'node:assert/strict'
import {CompanionSession,timeReferences} from '../web/companion-session.mjs'
import {WatchStudy} from '../web/watch-study.mjs'

test('numeric clocks resolve to media milliseconds without action keywords',()=>{
  for(const q of ['17:03~17:15','17분 3초에서 15초','17분 03초 ~ 17분 15초']){
    assert.deepEqual(timeReferences(q),[1023000,1035000])
  }
  assert.deepEqual(timeReferences('01:02:03'),[3723000])
  assert.deepEqual(timeReferences('713명이야?'),[])
})
test('same video reconnected is a new run with empty history and new speech ids',()=>{
  const app=new CompanionSession(),writes=[]
  app.ledger.setPersistenceHooks({onEvent:r=>writes.push(r)})
  const meta={videoId:'vid',title:'One',isLive:true,positionMs:15000}
  app.syncMedia(meta,1)
  const k=app.storageKey()
  app.ingestCaptionLine({text:'첫 문장',kind:'asr',mediaPosMs:12345})
  app.commitTurn('질문','답변')
  app.endShare()
  app.syncMedia(meta,2)
  assert.notEqual(app.storageKey(),k)
  assert.equal(app.history.length,0)
  assert.equal(app.platform().captions.length,0)
  app.ingestCaptionLine({text:'둘째 문장',kind:'caption',mediaPosMs:12345})
  assert.equal(writes.length,2)
  assert.notEqual(writes[0].appOrUrl,writes[1].appOrUrl)
  assert.equal(writes[0].eventType,'asr')
  assert.equal(writes[0].mediaPositionMs,12345)
  assert.deepEqual(app.platform().sources,[['caption','00:12']])
})
test('stale assistant responses are excluded outside current media',()=>{
  const app=new CompanionSession()
  const t=app.prepareRuntimeTurn('질문',[{role:'user',content:'이전 영상',run:'run-123'},{role:'user',content:'일반 대화'}])
  assert.deepEqual(t.history,[{role:'user',content:'일반 대화'}])
})
test('real watch duration cannot accumulate across a chat switch',()=>{
  const study=new WatchStudy()
  const st={connected:true,client:'airi-chrome-mv3'}
  const q={videoId:'same',site:'youtube',watchable:true,isLive:true,playbackStatus:'playing',playerMs:5200,runId:'a'}
  study.tick(q,100,st)
  assert.equal(study.tick({...q,playerMs:7200},2100,st).elapsed,2000)
  assert.equal(study.tick({...q,playerMs:9200,runId:'b'},4100,st).elapsed,0)
})
test('an observer frame has a per-run cooldown, and a stale model reply cannot cross runs',()=>{
  const app=new CompanionSession()
  app.syncMedia({title:'demo',videoId:'a',positionMs:200},1000)
  const first=app.takeObservation(2300)
  assert.equal(first.scope.canRequestFrame,true)
  const result={summary:'one',changes:{},frameIds:[20],seq:2,input:'requested',frameRequested:true}
  app.commitObservation(first,result)
  app.ingestCaptionLine({text:'new caption',kind:'caption'})
  assert.equal(app.takeObservation(7100).scope.canRequestFrame,false)
  app.syncMedia({title:'new',videoId:'b',positionMs:100},7200)
  assert.equal(app.commitObservation(first,result),false)
  assert.equal(app.takeObservation(8900).scope.canRequestFrame,true)
})
