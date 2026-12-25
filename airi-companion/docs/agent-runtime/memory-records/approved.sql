-- One owner, one preference key. The host grants read access independently.
-- The data cutoff is historical. Revocation, replacement and expiry apply NOW.
SELECT n.id, json_extract(n.body,'$.data.value') AS preference
FROM record n
WHERE :can_read=1 AND n.kind='note' AND n.seq<=:cutoff
  AND json_extract(n.body,'$.data.key')=:key
  AND json_extract(n.body,'$.data.decision')='approved'
  AND coalesce(json_extract(n.body,'$.data.expiresAtMs'),9223372036854775807)>:now_ms
  AND NOT EXISTS (SELECT 1 FROM record r WHERE r.replaces=n.id)
  AND NOT EXISTS (
    SELECT 1 FROM link l JOIN record revision ON revision.replaces=l.parent
    WHERE l.child=n.id
  )
ORDER BY n.seq DESC;
