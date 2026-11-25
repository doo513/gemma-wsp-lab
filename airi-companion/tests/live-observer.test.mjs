import assert from 'node:assert/strict'
import test from 'node:test'
import { LiveObserver } from '../web/live-observer.mjs'
import { VideoBlocks } from '../web/live-video.mjs'
import { ConversationEvents, groundedRecallDay, situationParts } from '../web/conversation-events.mjs'

const frame = (id, at, fraction = 0, source = 'chrome') => ({ id, capturedAt: at, importanceScope: source,
  image: id, sampleHash: id, changedPixels: fraction, motion: { kind: fraction >= 0.35 ? 'cut' : 'still' } })

test('ordinary observation uses a single image; a cut preserves its ordered pair and static repeats cost no inference', () => {
  const observer = new LiveObserver()
  const ring = new VideoBlocks()
  const a = frame('a', 10000), b = frame('b', 11200, 0.8)
  observer.offer(a, 10000)
  assert.equal(observer.take(10000, ring).kind, 'image')
  observer.offer(a, 11000)
  assert.equal(observer.take(11000, ring), null)
  observer.offer(b, 11200)
  assert.equal(observer.take(11200, ring),null)
  const change = observer.take(11500, ring)
  assert.deepEqual([change.kind, change.before.frame.id, change.before.at, change.frame.id, change.at], ['pair', 'a', 11000, 'b', 11200])
  observer.offer(frame('c', 12000, 0.9, 'another window'), 12000)
  assert.equal(observer.take(12000, ring).kind, 'image')
})

test('only an explicit motion request remuxes the matching short clip; re-review is bounded to the same source', () => {
  const observer = new LiveObserver(), ring = new VideoBlocks(undefined, true)
  for (const start of [8000, 10000, 12000]) ring.add({ start, end: start+2000, scope:'chrome', bytes:4, packets:[{}] })
  const a = frame('a', 11000)
  observer.offer(a, 11000)
  const item = observer.take(11000, ring)
  assert.equal(observer.take(12500, ring), null)
  observer.requestMotion(item)
  const motion = observer.take(12500, ring)
  assert.deepEqual([motion.kind, motion.batch.start, motion.batch.end], ['video', 8000, 12000])
  observer.requestMotion(motion)
  assert.equal(observer.take(12900, ring), null)
  assert.equal(ring.around(11000, 'other'), null)
})

test('a live image is reviewed before the exact failed evidence is replayed once', () => {
  const observer = new LiveObserver(), ring = new VideoBlocks()
  observer.offer(frame('a',10000),10000)
  const failed = observer.take(10000,ring)
  observer.offer(frame('b',10600),10600)
  observer.retry(failed,10700)
  assert.equal(observer.take(10700,ring).frame.id,'b')
  assert.equal(observer.take(10800,ring),null)
  assert.equal(observer.take(11400,ring),failed)
  observer.retry(failed,11500)
  assert.equal(observer.take(12500,ring),null)
})

test('a late important event survives the latest-two cutoff, trimming and independent recipient acknowledgments', () => {
  const scope = {shareId:'s',source:'Chrome'}
  const book = new ConversationEvents('test', [])
  book.startShare(scope.shareId)
  const put = (id,at,committedAt,important=false) => book.recordView(scope,id,{at,frame:frame(id,at)},committedAt,
    {fact:id,state:'observed',importance:important?'high':'normal'})
  put('next',11000,11400); put('current',12000,12400); put('late',8000,13000,true); put('future',12700,12800,true)
  const snap = (recipient, knownBy) => book.situation(scope,12500,[],false,{recipient,knownBy})
  assert.equal(snap('chat',12500).unread.length,0)
  const s=snap('chat',13100)
  assert.deepEqual(s.views.map(v=>v.id),['next','current'])
  assert.deepEqual(s.unread.map(v=>v.id),['late'])
  const key=s.unread[0].key
  assert.ok(situationParts(s).some(p=>p.airi_record_key===key && p.text.includes('late')))
  book.acknowledge('s','chat',[s.views.at(-1).key])
  assert.equal(snap('chat',13200).unread[0].key,key)
  book.acknowledge('s','chat',[key])
  assert.equal(snap('chat',13200).unread.length,0)
  assert.equal(snap('initiative',13200).unread[0].key,key)
})

test('pixel confirmation extends the same record only across identical, continuously sampled evidence', () => {
  const scope = {shareId:'scope',source:'Chrome'}
  const book = new ConversationEvents('test', [])
  book.startShare(scope.shareId)
  const stable = frame('still', 10000)
  book.recordView(scope, 'event', {at:10000,frame:stable}, 10500, {fact:'stationary',state:'observed'})
  for (let at=10250; at<=15500; at+=250) book.trackVisible(scope.shareId, {at,frame:stable})
  book.trackVisible(scope.shareId, {at:15750,frame:frame('changed',15750)})
  book.trackVisible(scope.shareId, {at:16000,frame:stable})
  assert.equal(book.events.size,1)
  const saved=book.events.get('event')
  assert.equal(saved.visual.confirmedThrough,15500)
  assert.equal(saved.at,10000)
  assert.equal(book.situation(scope,13250).views[0].confirmedThrough,13250)
  assert.equal(book.situation(scope,16000).views[0].confirmedThrough,15500)
})

test('active share recall can find a past label outside the recent pair even without an exported document', () => {
  const scope = {shareId:'s',source:'Chrome'}, book = new ConversationEvents('chat',[])
  book.startShare(scope.shareId)
  for (const [id, at, fact] of [['building',1000,'건물 외벽에 ALPHA가 표시됨'],['speaker',2000,'발표자'],['slide',3000,'도표']]) {
    book.recordView(scope,id,{at,frame:frame(id,at)},at+10,{fact,state:'observed'})
  }
  const parts=book.recallParts(scope,'건물 외벽의 영문 표기',4000)
  assert.ok(parts.some(p=>p.airi_record_key==='v/building/building' && p.text.includes('ALPHA')))
  assert.deepEqual(book.recallParts({...scope,shareId:'another'},'건물 외벽',4000),[])
  assert.deepEqual(book.recallParts(scope,'건물 외벽',4000,[],{until:500}),[])
})

test('an inferred yesterday never excludes current-session evidence without the corresponding calendar expression', () => {
  const at = new Date(2026,10,25,15).getTime()
  assert.equal(groundedRecallDay('yesterday','초반에 본 건물의 영문 표기를 기록에서 찾아줘.',at),'any')
  assert.equal(groundedRecallDay('yesterday','슬라이드에 뜬 영어 제목을 기록에서 찾아줘.',at),'any')
  assert.equal(groundedRecallDay('yesterday','영어제목을 알려줘.',at),'any')
  assert.equal(groundedRecallDay('yesterday','어제 내가 고친 장면을 찾아줘',at),'yesterday')
  assert.equal(groundedRecallDay('today','Find the slide from today',at),'today')
  assert.equal(groundedRecallDay('yesterday','2026-11-24에 본 장면',at),'yesterday')
  assert.equal(groundedRecallDay('any','오늘',at),'any')
})
