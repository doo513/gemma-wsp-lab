// Serialise writes across candidates; repeated polls of the same gate add no new information.
export function createProactiveTrace(write, clock, onError) {
  let writes = Promise.resolve()
  return (shareId, eventId, capturedAt, readyAt) => {
    let last = '', closed = false
    return (stage, reason, fields = {}) => {
      const key = stage + '/' + reason
      if (closed || key === last) return
      last = key
      closed = stage === 'end'
      const entry = { shareId, eventId, capturedAt, readyAt, at: clock(), stage, reason, ...fields }
      writes = writes.then(() => write(entry)).catch(onError)
    }
  }
}
