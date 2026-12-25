-- One bounded read of a single source and a single time axis.
-- The caller captures :cutoff before starting the turn.
-- Return a stable sequence ordered by event position, with seq for equal times.
-- Accepted records already passed access and reference checks on write.
WITH RECURSIVE invalid(id) AS (
  SELECT replaces FROM record
    WHERE session=:session AND seq<=:cutoff AND replaces IS NOT NULL
  UNION
  SELECT l.child FROM link l JOIN invalid i ON l.parent=i.id
    JOIN record c ON c.id=l.child
    WHERE c.seq<=:cutoff AND c.session=:session AND c.kind IN ('observation','summary')
)
SELECT r.seq, r.id, r.t0, r.t1, r.kind, json_extract(r.body,'$.data') AS data
FROM record r
WHERE r.session=:session AND r.run=:run AND r.source=:source AND r.gen=:gen
  AND r.seq<=:cutoff AND r.axis=:axis AND r.kind=:kind
  AND r.t0<:stop AND (r.t1>:start OR (r.t1 IS NULL AND r.t0>=:start))
  AND NOT EXISTS (SELECT 1 FROM invalid i WHERE i.id=r.id)
  AND (:term='' OR instr(lower(json_extract(r.body,'$.data.text')),lower(:term))>0)
ORDER BY r.t0, r.seq;
