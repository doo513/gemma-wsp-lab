-- Isolated example only. One owner per database. Validate JSON before INSERT.
PRAGMA foreign_keys = ON;

CREATE TABLE record (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  body TEXT NOT NULL CHECK (json_valid(body)),
  id TEXT GENERATED ALWAYS AS (json_extract(body,'$.id')) STORED NOT NULL UNIQUE,
  kind TEXT GENERATED ALWAYS AS (json_extract(body,'$.kind')) STORED NOT NULL,
  session TEXT GENERATED ALWAYS AS (json_extract(body,'$.scope.sessionId')) STORED NOT NULL,
  run TEXT GENERATED ALWAYS AS (json_extract(body,'$.scope.runId')) STORED,
  source TEXT GENERATED ALWAYS AS (json_extract(body,'$.scope.sourceId')) STORED,
  gen INTEGER GENERATED ALWAYS AS (json_extract(body,'$.scope.generation')) STORED,
  event_ms INTEGER GENERATED ALWAYS AS (json_extract(body,'$.time.eventAtMs')) STORED,
  recorded_ms INTEGER GENERATED ALWAYS AS (json_extract(body,'$.time.recordedAtMs')) STORED NOT NULL,
  axis TEXT GENERATED ALWAYS AS (json_extract(body,'$.time.position.axis')) STORED,
  t0 INTEGER GENERATED ALWAYS AS (json_extract(body,'$.time.position.startMs')) STORED,
  t1 INTEGER GENERATED ALWAYS AS (json_extract(body,'$.time.position.endMs')) STORED,
  replaces TEXT GENERATED ALWAYS AS (json_extract(body,'$.replaces')) STORED UNIQUE REFERENCES record(id),
  CHECK (t1 IS NULL OR t1 > t0),
  CHECK (replaces IS NULL OR replaces <> id)
);

CREATE INDEX timeline_by_scope ON record(session,run,source,gen,axis,t0,seq);
CREATE INDEX session_history ON record(session,kind,seq);
CREATE INDEX fact_history ON record(session,run,source,gen,axis,
  json_extract(body,'$.data.subject'), json_extract(body,'$.data.field'), t0,seq)
  WHERE kind='observation';

-- Records and references commit together. refs point to prior records.
CREATE TABLE link (
  child TEXT NOT NULL REFERENCES record(id),
  parent TEXT NOT NULL REFERENCES record(id),
  PRIMARY KEY(child,parent),
  CHECK(child <> parent)
);
CREATE INDEX dependencies ON link(parent,child);
CREATE TRIGGER link_evidence AFTER INSERT ON record BEGIN
  INSERT INTO link(child,parent)
    SELECT NEW.id,value FROM json_each(NEW.body,'$.refs');
END;

-- Availability is checked at access time, even for a past snapshot.
-- No image bytes, URL or private file path are stored in the example.
CREATE TABLE asset (
  id TEXT PRIMARY KEY NOT NULL,
  source_record TEXT NOT NULL UNIQUE REFERENCES record(id),
  state TEXT NOT NULL CHECK(state IN ('available','expired','restricted','deleted'))
);
