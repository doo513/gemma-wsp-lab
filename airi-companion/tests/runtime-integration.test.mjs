import test from 'node:test'
import assert from 'node:assert/strict'
import { EpisodeEngine } from '../web/episode-engine.mjs'

const video = (videoId, positionMs=30_000) => ({
  videoId, positionMs, title:'공유 테스트', playbackStatus:'playing', durationMs:3_000_000,
})
function frame(engine,n){
  return engine.ingestBeat('경기장 | 선수들 | 골대 앞에 선수들이 모임', {
    newestFrameMs:10000*n, mediaPosMs:10000*n, frameIds:[n],
    stateDelta:[{op:'set', key:'score', val:n+'-0',conf:'confirmed'}],nowMs:10000*n+300,
  })
}

test('runtime turn supplies text, fixed scope and no phrase-specific action',()=>{
  const e=new EpisodeEngine()
  e.syncMedia(video('a'),5000)
  for (const q of ['새로고침해 줘','새로고침하지 마','글자는 읽지 마','스포 없이 알려줘','이전과 비교해 줘']){
    const turn=e.prepareRuntimeTurn(q)
    assert.equal(turn.intentKind,'agent')
    assert.equal(turn.messages.at(-1).content,q)
    assert.equal(turn.attachFrame,false)
    assert.equal(turn.attachAudio,false)
    assert.equal(turn.suggestedAction,undefined)
    assert.equal(turn.scope.mediaKey,'video:a')
  }
})

test('single still reaches observation before expiration, including while answering',()=>{
  const e=new EpisodeEngine()
  e.syncMedia(video('a'),1000)
  e.ingestVisualTick({lastEncodedMs:1001,sceneCut:true,captureStale:false},1002)
  e.beginAnswerTurn()
  assert.equal(e.shouldObserveBeat(2100,{allowConcurrentObserve:true}).allow,true)
  assert.equal(e.shouldObserveBeat(2100,{allowConcurrentObserve:false}).allow,false)
})

test('same summary can carry new state, same video restores, new video stays separate',()=>{
  const e=new EpisodeEngine()
  e.syncMedia(video('a'),1000)
  assert.equal(frame(e,1),true)
  const a=e.prepareRuntimeTurn('현재 상태')
  assert.equal(frame(e,2),true)
  assert.match(a.dynamicSystemSuffix,/1-0/)
  assert.doesNotMatch(a.dynamicSystemSuffix,/2-0/)
  const f=new EpisodeEngine()
  f.ledger.restoreSessionPayload({stateCard:e.ledger.exportStateCardSnapshot(),sessionId:e.ledger.sessionId})
  f.syncMedia(video('a'),30000)
  assert.match(f.prepareRuntimeTurn('현재 상태').dynamicSystemSuffix,/2-0/)
  f.syncMedia(video('b'),40000)
  assert.doesNotMatch(f.prepareRuntimeTurn('현재 상태').dynamicSystemSuffix,/2-0/)
})

test('partial index does not suppress later observation and negative requests never unmask future captions',()=>{
  const e=new EpisodeEngine()
  e.syncMedia(video('a',2400000),1000)
  const segments=Array.from({length:1000},(_,i)=>({text:'문장'+i,startMs:3000*i}))
  assert.equal(e.ingestVodIndex({videoId:'other',segments}),false)
  e.ingestVodIndex({videoId:'a',segments})
  assert.equal(e.hasVodIndexCoverage(),false)
  e.syncMedia(video('a',0),2000)
  e.notePlaybackJump(2,'rewind',2001)
  const turn=e.prepareRuntimeTurn('스포 없이 지금까지 요약해줘')
  assert.doesNotMatch(turn.dynamicSystemSuffix,/문장1/)
})

test('tool completion checkpoints arguments without waiting for another observation',()=>{
  const e=new EpisodeEngine()
  let card
  e.ledger.setPersistenceHooks({onStateCard:c=>{card=c}})
  e.recordToolOutcome({goal:'확인',tool:'search_transcript',args:{query:'파랑새'},result:'발견'})
  assert.equal(card.tasks[0].args.query,'파랑새')
})

test('numeric changes survive caption similarity even with an empty model delta',()=>{
  const e=new EpisodeEngine()
  e.syncMedia(video('a'),1000)
  for (const n of [1,2]) {
    assert.ok(e.ingestBeat('축구 경기의 현재 점수판에는 서울과 부산이 '+n+' 대 0으로 표시됩니다.', {
      newestFrameMs:n*10000, nowMs:n*10000+500, mediaPosMs:n*10000,
    }))
  }
  assert.equal(e.ledger.events.at(-1).appOrUrl, 'video:a')
  assert.equal(e.beatLog.length,2)
})
