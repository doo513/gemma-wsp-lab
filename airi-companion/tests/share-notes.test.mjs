import assert from 'node:assert/strict'
import test from 'node:test'
import { ShareNotes, SHARE_NOTE_INTERVAL_MS, shareNotesContext } from '../web/share-notes.mjs'

function fixture(save) {
  let now = 1000
  const saved = []
  const journal = new ShareNotes({
    clock: () => now,
    save: save || (async draft => ({ ...draft, text: '공유 기록' })),
    onSaved: (session, note) => saved.push({ session, note }),
    onStatus: () => {},
  })
  return { journal, saved, at: time => { now = time } }
}

test('fifteen-minute records use captured evidence from the matching session and period', async () => {
  const { journal, saved, at } = fixture()
  const start = 1000
  const boundary = start + SHARE_NOTE_INTERVAL_MS
  journal.start({ sessionId: 'one', shareId: 'screen', source: '동영상', at: start })
  at(start + 10000)
  journal.observe('views', { end: start + 10000, text: '초반 장면' })
  at(boundary - 5000)
  journal.observe('lines', { end: boundary - 5000, source: 'transcript', text: '마지막 음성 후보' })
  journal.collectDue(boundary - 1)
  assert.equal(journal.pending.length, 0)
  at(boundary + 1000)
  journal.observe('views', { end: boundary + 1000, text: '다음 구간 장면' })
  await journal.flush()
  assert.equal(saved[0].session, 'one')
  assert.equal(saved[0].note.until, boundary)
  assert.match(saved[0].note.evidence, /초반 장면/)
  assert.match(saved[0].note.evidence, /transcript 마지막 음성 후보/)
  assert.doesNotMatch(saved[0].note.evidence, /다음 구간/)
  journal.stop('screen', boundary + 5000)
  journal.start({ sessionId: 'two', shareId: 'other', source: '브라우저', at: boundary + 5000 })
  await journal.flush()
  assert.equal(saved[1].session, 'one')
  assert.equal(saved[1].note.reason, 'stop')
  assert.match(saved[1].note.evidence, /다음 구간 장면/)
})

test('context trimming can save an earlier note without moving the regular boundary', async () => {
  const { journal, saved, at } = fixture()
  journal.start({ sessionId: 'one', shareId: 'screen', source: '공유', at: 1000 })
  journal.observe('views', { end: 2000, text: '장면' })
  journal.beforeContextTrim(30000)
  assert.equal(journal.pending.length, 0)
  at(62000)
  journal.beforeContextTrim(62000)
  await journal.flush()
  assert.equal(saved[0].note.reason, 'context')
  assert.equal(journal.active.from, 62000)
  assert.equal(journal.active.next, 1000 + SHARE_NOTE_INTERVAL_MS)
  assert.equal(shareNotesContext([saved[0].note], 61000), '')
  assert.match(shareNotesContext([saved[0].note], 62000), /공유 기록/)
})

test('the chat waits for the same output job and a failed record stays available for retry', async () => {
  let attempts = 0
  let finish
  const { journal, saved, at } = fixture(draft => {
    if (++attempts === 1) throw Error('temporary failure')
    return new Promise(resolve => { finish = () => resolve({ ...draft, text: '저장 성공' }) })
  })
  journal.start({ sessionId: 'one', shareId: 'screen', source: '공유', at: 1000 })
  journal.stop('screen', 5000)
  await journal.flush()
  assert.equal(journal.pending.length, 1)
  assert.equal(saved.length, 0)
  at(33000)
  const fromTimer = journal.flush()
  const beforeAnswer = journal.flush()
  assert.equal(fromTimer, beforeAnswer)
  await Promise.resolve()
  assert.equal(saved.length, 0)
  finish()
  await beforeAnswer
  assert.equal(journal.pending.length, 0)
  assert.equal(saved[0].note.text, '저장 성공')
})
