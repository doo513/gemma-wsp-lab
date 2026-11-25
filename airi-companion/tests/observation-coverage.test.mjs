import assert from 'node:assert/strict'
import test from 'node:test'
import { ObservationCoverage, coverageSummary } from '../web/observation-coverage.mjs'
import { ConversationEvents, situationParts } from '../web/conversation-events.mjs'

const start = 120000
const scope = { id:'crop-a', shareId:'share-a', source:'Chrome', start }

test('isolated image samples leave holes; later recovery changes only the bins it checked', () => {
  const ledger = new ObservationCoverage()
  ledger.begin(scope)
  for (const delta of [0,250,500,750,1250,1500]) ledger.capture(scope.id,start+delta)
  ledger.unavailable(scope.id,start+1000)
  ledger.skipped(scope.id,start+250)
  ledger.observe(scope.id,{ at:start+750, coverage:{frames:[{at:start},{at:start+750}]} })
  ledger.observe(scope.id,{ video:{start:start+1250,end:start+1500} })
  const submitted = ledger.recent(start+1750)
  assert.deepEqual(submitted.counts,{image:2,same:0,clip:1,skipped:1,unreviewed:2,unavailable:1,noSample:0})
  ledger.observe(scope.id,{at:start+250})
  ledger.identical(scope.id,start+1250,start+1500)
  assert.equal(ledger.recent(start+1750).counts.skipped,0)
  assert.equal(ledger.recent(start+1750).counts.same,2)
  assert.equal(submitted.counts.skipped,1)
  const parts=situationParts({cutoff:start+1750,views:[],speech:[],pendingAudio:[],coverageAtQuestion:submitted})
  assert.ok(parts.some(p=>p.text.includes('unavailable') && p.text.includes('unreviewed')))
})

test('missing minutes, point evidence, source changes and late writes remain distinct after reopening', async () => {
  const rows=[]
  const ledger=new ObservationCoverage(async blocks=>rows.push(...blocks))
  ledger.begin(scope)
  ledger.capture(scope.id,start+100)
  ledger.observe(scope.id,{at:start+100})
  ledger.capture(scope.id,start+120100)
  ledger.begin({...scope,id:'crop-b',start:start+120500})
  ledger.observe(scope.id,{at:start+120600})
  ledger.capture('crop-b',start+120600)
  ledger.end(scope.shareId,start+121000)
  await ledger.flush()
  const prev=rows.filter(r=>r.scopeId===scope.id)
  assert.equal(coverageSummary(prev,start+60000,start+120000).counts.noSample,240)
  assert.ok(prev.some(b=>b.closed))
  const restored=new ObservationCoverage()
  restored.restore(rows)
  assert.equal(restored.scope.id,'crop-b')
  assert.equal(restored.recent(start+900000).until,start+121000)
  assert.equal(restored.recent(start+900000).counts.image,0)
})

test('failed checkpoints and concurrent samples are retried without losing either update', async () => {
  let reject, rounds=0
  const saved=[]
  const ledger=new ObservationCoverage(async batch=>{
    if (++rounds===1) await new Promise((_,r)=>{reject=r})
    saved.push(batch)
  })
  ledger.begin(scope)
  ledger.capture(scope.id,start)
  const first=ledger.flush()
  await Promise.resolve()
  ledger.observe(scope.id,{at:start+500})
  reject(new Error('temporary write failure'))
  await assert.rejects(first)
  ledger.end(scope.shareId,start+1000)
  await ledger.flush()
  assert.equal(saved.at(-1)[0].slots[0],1)
  assert.equal(saved.at(-1)[0].slots[2],3)
})

test('the latest observation of an old crop is not current evidence in a new crop of the same window', () => {
  const events = new ConversationEvents('chat', [])
  events.startShare(scope.shareId)
  const frame = { id:'frame', image:'image', sampleHash:'identical', capturedAt:start }
  events.recordView(scope, 'observation', {at:start,frame,scopeId:scope.id}, start+50, {fact:'old window region'})
  const other = {...scope,scopeId:'crop-b'}
  assert.equal(events.trackVisible(scope.shareId,{at:start+250,frame},other.scopeId),undefined)
  assert.deepEqual(events.situation(other,start+300).views,[])
  assert.equal(events.situation({...scope,scopeId:scope.id},start+300).views[0].id,'observation')
})
