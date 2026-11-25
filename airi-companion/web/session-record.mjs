// The optional export contains text. The active conversation owns temporary images.
export class SessionRecord {
  constructor(invoke, { session, source, startedAt, audioToken, conversationId }, ready = Promise.resolve()) {
    this.invoke = invoke
    this.id = crypto.randomUUID()
    this.startedAt = startedAt
    this.ready = ready.then(() => invoke('start_session_record', { id: this.id, session, source, startedAt, audioToken, conversationId }))
  }

  async finish(snapshot, audioStopped) {
    await this.ready
    await audioStopped
    return this.invoke('finish_session_record', { id: this.id, snapshot })
  }

  async discard() {
    await this.ready.catch(() => {})
    await this.invoke('discard_session_record', { id: this.id })
  }
}

export function scopeArchiveQuestion(messages, compareCurrent = false) {
  const last = messages.at(-1)
  if (!Array.isArray(last?.content)) return
  last.content = last.content.filter((part,index) => index === 0 ||
    part.airi_evidence_window === 'user_attachment' || (compareCurrent && part.airi_evidence_window === 'current_view'))
}

export function attachRecordedMemory(messages, hits, includeImage = false) {
  if (!hits.length) return
  const last = messages.at(-1)
  if (!last) return
  const history = hits.map(({ image, ...source }) => source)
  const parts = Array.isArray(last.content) ? last.content : [{ type: 'text', text: last.content }]
  parts.push({
    type: 'text',
    airi_evidence_window: 'archive',
    text: '[저장한 과거 공유 기록] 현재 화면과 시각을 구별한다. 전사·모델 관찰은 출처가 적힌 참고 자료다.\n' + JSON.stringify(history),
  })
  if (includeImage || !parts.some(part => part.type === 'image_url')) {
    const hit = hits.find(item => item.image)
    if (hit) {
      parts.push({ type: 'text', airi_evidence_window: 'archive', text: `Captured screen frame at 기록 ${hit.id} 경과 ${hit.imageAt || hit.at} (과거 화면)` })
      parts.push({ type: 'image_url', airi_evidence_window: 'archive', image_url: { url: hit.image } })
    }
  }
  last.content = parts
}
