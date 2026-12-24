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
