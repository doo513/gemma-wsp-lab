import test from 'node:test'
import assert from 'node:assert/strict'
import { WatchStudy, describeTools } from '../web/watch-study.mjs'
import { CompanionSession } from '../web/companion-session.mjs'

const status = { connected:true,client:'airi-chrome-mv3' }
const tick = (time,flags={}) => ({site:'youtube',videoId:'v',isLive:false,watchable:true,
  playbackStatus:'playing',playerMs:time,...flags})

test('non-extension, paused, ad, stale, stalled and seek intervals never count as watch time',()=>{
  const s=new WatchStudy()
  assert.equal(s.tick(tick(0),0,{...status,client:'runtime-benchmark'}),null)
  s.tick(tick(0),0,status)
  assert.equal(s.tick(tick(3000),3000,status).elapsed,3000)
  s.tick(tick(6000,{isAd:true}),6000,status)
  s.tick(tick(9000),9000,status)
  s.tick(tick(12000,{playbackStatus:'paused'}),12000,status)
  s.tick(tick(15000),15000,status)
  s.tick(tick(15000),18000,status)
  s.tick(tick(18000,{seeked:true}),21000,status)
  s.tick(tick(45000),45000,status)
  s.tick(tick(175000),48000,status)
  assert.equal(s.runs.get('vod-v').elapsed,3000)
})

test('question schedule runs only once per due checkpoint and never carries time between sources',async()=>{
  const s=new WatchStudy()
  const asked=[],rows=[]
  const update=ms=>s.update(tick(ms),{connected:true,extBridge:status},
    async text=>{asked.push(text);return {toolsUsed:[]}},v=>rows.push(v),ms)
  for(let ms=0;ms<=1866000;ms+=3000) await update(ms)
  assert.equal(asked.length,7)
  assert.equal(rows.find(x=>x.stage==='complete').elapsedMs,1860000)
  assert.equal(s.tick(tick(1869000,{isLive:true}),1869000,status).elapsed,0)
})

test('native observation delivery mirrors the event without a second IPC write',()=>{
  const s=new CompanionSession()
  s.syncMedia({title:'test',videoId:'v',positionMs:31000},1000)
  let writes=0
  s.ledger.setPersistenceHooks({onEvent:()=>writes++,onStateCard:()=>writes++})
  s.commitObservation(s.takeObservation(5000),{eventId:'obs-039b35',seq:3,input:'platform',summary:'score 2-0',frameIds:[],changes:{score:'2-0'}})
  assert.equal(s.ledger.events[0].eventId,'obs-039b35')
  assert.equal(s.ledger.stateCard.get('media.score').value,'2-0')
  assert.equal(writes,0)
})

test('tool labels distinguish rejected, empty, failed, returned and direct answers',()=>{
  const label=step=>describeTools({toolSteps:[{tool:'search_transcript',...step}]})
  assert.match(label({executed:false,error:'bad'}),/실행 거절/)
  assert.match(label({found:false}),/결과 없음/)
  assert.match(label({error:'unavailable'}),/실행 오류/)
  assert.match(label({found:true}),/결과 수신/)
  assert.equal(describeTools({toolSteps:[]}), '도구 미사용')
})

test('a clock uses its original anchor and stalls after a missing heartbeat, pause freezes it',()=>{
  const s=new CompanionSession()
  const video={videoId:'v',positionMs:4500,playbackRate:2,playbackStatus:'playing'}
  s.syncMedia(video,1000)
  s.refreshClock(1800)
  assert.equal(s.current.positionMs,6100)
  s.refreshClock(2000)
  assert.equal(s.current.positionMs,6500)
  s.refreshClock(12300)
  assert.equal(s.current.positionMs,10900)
  s.syncMedia({...video,positionMs:11100,playbackStatus:'paused'},12500)
  s.refreshClock(13500)
  assert.equal(s.current.positionMs,11100)
})

test('a question completed during a brief ad is not submitted twice on resume',async()=>{
  const s=new WatchStudy()
  const asks=[],reported=[]
  const runId='run-1'
  const update=n=>s.update(tick(n,{runId}),{connected:true,extBridge:status},async q=>{
    asks.push(q);s.detach();return {run:runId,toolsUsed:[]}
  },v=>reported.push(v),n)
  for(let n=0;n<90000;n+=3000)await update(n)
  assert.equal(asks.length,1)
  assert.equal(reported.filter(r=>r.stage==='question').length,1)
})

test('field checks ask about audience only on live and preserve the same core eight checkpoints',async()=>{
  for(const live of [false,true]){
    const s=new WatchStudy(true),log=[]
    for(let t=0;t<=724000;t+=3000)await s.update(tick(t,{isLive:live}),{connected:true,extBridge:status},async()=>({}),x=>log.push(x),t)
    assert.deepEqual(log.filter(x=>x.stage==='question').map(x=>x.minute),
      live?[0.25,1,2.5,4.5,6,7.5,8.5,9.5,10.5,12]:[1,2.5,4.5,6,7.5,9.5,10.5,12])
  }
})
