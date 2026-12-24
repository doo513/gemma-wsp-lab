import test from 'node:test'
import assert from 'node:assert/strict'
import vm from 'node:vm'
import { readFileSync } from 'node:fs'
import { CompanionSession } from '../web/companion-session.mjs'

const box = vm.createContext({})
vm.runInContext(readFileSync(new URL('../extension/frame-provider.js',import.meta.url),'utf8'),box)
const {SceneSampler}=box.AiriFrames

function rgb(level) {
  return new Uint8Array(48*30*4).fill(level)
}

test('VOD captures an opening, suppresses duplicates and notices a small local change and its reversal',()=>{
  const gate = new SceneSampler()
  const first=rgb(40), changed=rgb(40)
  changed.fill(225,0,4*5)
  assert.equal(gate.select(first,0),'opening')
  for(let t=500;t<=15000;t+=500) assert.equal(gate.select(rgb(41),t),null)
  assert.equal(gate.select(changed,15500),'change')
  assert.equal(gate.select(changed,16000),null)
  assert.equal(gate.select(first,17500),'change')
  gate.reset()
  assert.equal(gate.select(first,18000),'opening')
})

test('sustained motion is bounded without erasing the final settled state',()=>{
  const gate=new SceneSampler()
  const selected=[]
  for(let t=0;t<=12000;t+=500){
    const reason=gate.select(rgb(t/500*9),t)
    if(reason)selected.push(t)
  }
  assert.deepEqual(selected,[0,4000,8000,12000])
  assert.equal(gate.select(rgb(0),12500),null)
  assert.equal(gate.select(rgb(0),13000),null)
  assert.equal(gate.select(rgb(0),13500),'cut')
  assert.equal(gate.select(rgb(0),20000),null)
})

const packet={videoId:'web-1',title:'Silent',positionMs:0,isLive:false,playbackStatus:'playing',
  adaptiveVod:true,frameEpoch:2,connectionSeq:10,shareId:'one',playbackGen:1}
const shot=(frameId,capturedAt,mods={})=>({frameId,capturedAt,mediaPosMs:capturedAt-1000,
  connectionSeq:10,videoId:'web-1',frameEpoch:2,playbackGen:1,...mods})
function opened(opts={}) {
  const s=new CompanionSession()
  s.syncMedia({...packet,...opts},1000)
  return s
}

test('a silent presentation triggers inference once per new scene and carries a bounded comparison',()=>{
  const s=opened()
  assert.ok(s.ingestScene(shot(1,1200),1250))
  const first=s.takeObservation(1250)
  assert.deepEqual(first.scope.sceneIds,[1])
  s.commitObservation(first,{summary:'opening',mediaPosMs:200,input:'scene',frameIds:[1],seq:1,changes:{}})
  assert.equal(s.takeObservation(7600),null)
  assert.ok(s.ingestScene(shot(2,8200),8250))
  const next=s.takeObservation(8250)
  assert.deepEqual(next.scope.sceneIds,[2])
  assert.equal(next.platform.previousObservations,undefined)
  assert.equal(s.beatLog.at(-1).text,'opening')
  assert.equal(s.takeObservation(14500),null)
  assert.ok(s.ingestScene(shot(3,25000),25050))
  assert.deepEqual(s.takeObservation(25050).scope.sceneIds,[3])
})

test('a busy observer keeps the first pending change and the latest, then discards them on seek',()=>{
  const s=opened()
  s.ingestScene(shot(1,1100),1100)
  s.takeObservation(1100)
  for(let i=2;i<=6;i++) s.ingestScene(shot(i,i*1000),i*1000)
  assert.equal(s.scenes.length,2)
  assert.deepEqual(s.takeObservation(6100).scope.sceneIds,[2,6])
  s.ingestScene(shot(7,7100),7150)
  s.notePlaybackJump(2)
  assert.equal(s.scenes.length,0)
  assert.equal(s.priorScene,null)
  assert.equal(s.ingestScene(shot(8,8100),8150),false)
})

test('new documents, old connections, paused input and explicit demand mode reject unsolicited samples',()=>{
  const s=opened()
  for(const overrides of [{connectionSeq:11},{videoId:'web-2'},{frameEpoch:1},{playbackGen:4}])
    assert.equal(s.ingestScene(shot(1,1200,overrides),1250),false)
  assert.equal(s.ingestScene(shot(1,1200),11200),false)
  for(const opts of [{adaptiveVod:false},{playbackStatus:'paused'},{isLive:true}])
    assert.equal(opened(opts).ingestScene(shot(1,1200),1250),false)
})

test('spatial hint reports a single region only, ignores mixed backgrounds and multiple objects',()=>{
  const label=pixels=>{
    const gate=new SceneSampler()
    gate.select(pixels,0)
    return gate.region()
  }
  const square=(pixels,x,y)=>{
    for(let j=y;j<y+6;j++)for(let i=x;i<x+6;i++)pixels[(j*48+i)*4]=245
    return pixels
  }
  assert.equal(label(rgb(0)),null)
  const first=square(rgb(0),4,12)
  assert.deepEqual(Array.from(label(first)),[15,50,13,20])
  assert.equal(label(square(first,33,7)),null)
  assert.equal(label(square(rgb(0),0,15)),null)
})

test('only the latest unprocessed sample supplies location metadata',()=>{
  const s=opened()
  s.ingestScene(shot(1,1100,{regionHint:[12,16,25,10]}),1100)
  s.ingestScene(shot(2,2100,{regionHint:[80,50,25,10]}),2100)
  const take=s.takeObservation(2200)
  assert.deepEqual(take.scope.sceneIds,[1,2])
  assert.deepEqual(take.scope.regionHint,[80,50,25,10])
  assert.equal(s.ingestScene(shot(2,2150),2250),false)
  s.ingestScene(shot(3,7200),7200)
  assert.equal(s.takeObservation(7250).scope.regionHint,null)
})
