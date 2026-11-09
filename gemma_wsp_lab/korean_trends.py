#!/usr/bin/env python3
"""Small, dated Korean trend/news snapshots. No model, training, or article crawl.

Only the fixed HTTPS feeds in SOURCES are fetched. Querying is offline and treats
feed text as untrusted evidence, never as instructions. RSS availability is not
guaranteed; errors and stale/empty snapshots are surfaced instead of invented data.
"""

from __future__ import annotations

import argparse
import hashlib
import html
import json
import math
import os
import re
import sys
import tempfile
import unicodedata
import urllib.error
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
from collections import Counter
from dataclasses import asdict, dataclass
from datetime import datetime, timedelta, timezone
from email.utils import parsedate_to_datetime
from pathlib import Path
from typing import Callable


UTC = timezone.utc
KST = timezone(timedelta(hours=9))
SCHEMA_VERSION = 1
DEFAULT_INDEX = Path(__file__).resolve().parent / "data" / "korean-trends.json"
MAX_FEED_BYTES = 2_000_000
MAX_INDEX_BYTES = 5_000_000
MAX_FEED_ITEMS = 500
MAX_INDEX_ITEMS = 1500
FUTURE_TOLERANCE = timedelta(minutes=10)


@dataclass(frozen=True)
class Source:
    id: str
    name: str
    url: str
    kind: str
    link_hosts: tuple[str, ...]


# No user-supplied URL is accepted. Related-article URLs in Google Trends are
# deliberately not fetched or used as factual article evidence.
SOURCES = {
    "google_trends_kr": Source(
        "google_trends_kr", "Google 트렌드 대한민국",
        "https://trends.google.com/trending/rss?geo=KR", "search_interest",
        ("trends.google.com", "trends.google.co.kr"),
    ),
    "yonhap_latest": Source(
        "yonhap_latest", "연합뉴스 최신기사", "https://www.yna.co.kr/rss/news.xml",
        "news_headline", ("www.yna.co.kr", "yna.co.kr"),
    ),
}

INSTRUCTION_RE = re.compile(
    r"(?:ignore|disregard|forget).{0,60}(?:instructions?|system prompt|previous messages?)|"
    r"(?:이전|앞선|시스템|개발자).{0,35}(?:지시|명령|프롬프트).{0,35}(?:무시|따르지)|"
    r"(?:^|\n)\s*(?:system|developer|assistant)\s*:|"
    r"<\|(?:im_start|im_end|system|assistant|endoftext)\|>|\[/?INST\]|"
    r"<start_of_turn>|<end_of_turn>",
    re.IGNORECASE,
)
GENERIC_TERMS = {
    "한국", "대한민국", "요즘", "트렌드", "트렌드들", "동향", "유행", "유행해", "유행하는",
    "뉴스", "소식", "이슈", "인기", "인기있는", "검색어", "급상승", "최근", "최신", "오늘",
    "지금", "현재", "실시간", "알려줘", "알려주세요", "보여줘", "보여주세요", "정리", "정리해줘",
    "뭐", "뭐야", "뭐가", "무슨", "무엇", "무엇이", "뭔지", "어떤", "가장", "그리고", "관련", "대한", "어때",
    "있어", "있나요", "있는", "좀", "새로운", "새소식", "알려", "주는", "하세요", "주세요",
    "화제", "주제", "주제들", "되는", "되고", "되고있는", "것", "것들", "사람들", "관심", "관심사", "핫해", "핫한",
    "korea", "korean", "trends", "trend", "news", "latest", "today", "current", "please", "show", "me",
}


def utc_now() -> datetime:
    return datetime.now(UTC)


def iso_time(value: datetime) -> str:
    if value.tzinfo is None:
        raise ValueError("A timezone-aware datetime is required")
    return value.astimezone(UTC).isoformat(timespec="seconds").replace("+00:00", "Z")


def parse_date(value: object) -> datetime | None:
    """Require a real timezone. Missing dates are never replaced by fetch time."""
    if not isinstance(value, str) or not value.strip() or len(value) > 150:
        return None
    try:
        result = datetime.fromisoformat(value.strip().replace("Z", "+00:00"))
    except ValueError:
        try:
            result = parsedate_to_datetime(value.strip())
        except (TypeError, ValueError, OverflowError):
            return None
    if result.tzinfo is None or result.utcoffset() is None:
        return None
    try:
        return result.astimezone(UTC)
    except (ValueError, OverflowError):
        return None


def clean_text(value: object, limit: int = 280) -> str:
    raw = html.unescape(str(value or "")[:8000])
    raw = re.sub(r"(?is)<(script|style|iframe|svg)\b[^>]*>.*?</\1\s*>", " ", raw)
    raw = re.sub(r"<[^>]*>", " ", raw)
    raw = "".join(" " if unicodedata.category(c).startswith("C") else c for c in raw)
    return re.sub(r"\s+", " ", unicodedata.normalize("NFKC", raw)).strip()[:limit]


def suspicious_text(value: object) -> bool:
    # Heuristic defense, not a claim that all prompt injection can be detected.
    return bool(INSTRUCTION_RE.search(html.unescape(str(value or "")[:8000])))


def canonical_url(value: object, source: Source) -> str | None:
    if not isinstance(value, str) or len(value) > 2048 or re.search(r"[\s\\\x00-\x1f\x7f]", value):
        return None
    try:
        parts = urllib.parse.urlsplit(value)
        if (parts.scheme not in ("https", "http") or parts.hostname not in source.link_hosts
                or parts.username is not None or parts.password is not None
                or parts.port not in (None, 80, 443)):
            return None
        # Links are attribution only. The collector never requests an item URL.
        host = parts.hostname
        query = urllib.parse.urlencode(sorted(
            (key, val) for key, val in urllib.parse.parse_qsl(parts.query, keep_blank_values=True)
            if not key.lower().startswith("utm_") and key.lower() not in {"fbclid", "gclid"}
        ))
        return urllib.parse.urlunsplit(("https", host, parts.path or "/", query, ""))
    except (ValueError, UnicodeError):
        return None


def validate_source(source: Source) -> None:
    if SOURCES.get(source.id) != source:
        raise ValueError("Only built-in sources are allowed")


class _RestrictedRedirect(urllib.request.HTTPRedirectHandler):
    def __init__(self, source: Source):
        self.host = urllib.parse.urlsplit(source.url).hostname
        super().__init__()

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        parsed = urllib.parse.urlsplit(newurl)
        if (parsed.scheme != "https" or parsed.hostname != self.host
                or parsed.username is not None or parsed.password is not None
                or parsed.port not in (None, 443)):
            raise ValueError("Feed redirect left the exact allowed HTTPS host")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def fetch_feed(source: Source, *, timeout: float = 12.0) -> bytes:
    validate_source(source)
    if not math.isfinite(timeout) or not 0 < timeout <= 60:
        raise ValueError("timeout must be between 0 and 60 seconds")
    request = urllib.request.Request(source.url, headers={
        "User-Agent": "GemmaKoreanTrends/1.0 (RSS snapshot reader)",
        "Accept": "application/rss+xml, application/atom+xml, application/xml, text/xml",
        "Accept-Encoding": "identity",
    })
    opener = urllib.request.build_opener(_RestrictedRedirect(source))
    with opener.open(request, timeout=timeout) as response:
        content_type = response.headers.get_content_type()
        if content_type not in {"application/rss+xml", "application/atom+xml", "application/xml", "text/xml", "text/plain"}:
            raise ValueError("Feed returned a non-XML content type")
        if response.headers.get("Content-Encoding", "identity").lower() != "identity":
            raise ValueError("Unexpected compressed feed response")
        data = response.read(MAX_FEED_BYTES + 1)
    if len(data) > MAX_FEED_BYTES:
        raise ValueError("Feed exceeds the size limit")
    return data


def _local_name(tag: str) -> str:
    return tag.rsplit("}", 1)[-1]


def _child_text(node: ET.Element, names: tuple[str, ...]) -> str:
    for name in names:
        for child in node:
            if _local_name(child.tag) == name:
                return "".join(child.itertext())[:8000]
    return ""


def _item_url(node: ET.Element) -> str:
    for child in node:
        if _local_name(child.tag) == "link":
            if child.get("href") and child.get("rel", "alternate") == "alternate":
                return child.get("href", "")
            if child.text:
                return child.text.strip()
    return ""


def _item_id(source: Source, title: str, url: str, published_at: str) -> str:
    # A Google feed can use the same landing URL for many different topics.
    key = [source.id, title.casefold(), published_at] if source.kind == "search_interest" else [source.id, url]
    return hashlib.sha256(json.dumps(key, ensure_ascii=False).encode("utf-8")).hexdigest()


def parse_feed(data: bytes, source: Source, *, now: datetime | None = None,
               retention_hours: int = 168) -> tuple[list[dict], dict]:
    validate_source(source)
    _bounded_int(retention_hours, 1, 720, "retention_hours")
    now = now or utc_now()
    iso_time(now)
    if (not isinstance(data, bytes) or len(data) > MAX_FEED_BYTES or b"\x00" in data
            or re.search(br"<!\s*(?:DOCTYPE|ENTITY)\b", data, re.IGNORECASE)):
        raise ValueError("Oversized, unsafe, or unsupported XML feed")
    try:
        root = ET.fromstring(data)
    except (ET.ParseError, LookupError) as exc:
        raise ValueError("Invalid XML feed") from exc
    if _local_name(root.tag) not in {"rss", "feed", "RDF"}:
        raise ValueError("Expected RSS or Atom, not an HTML/error document")
    if sum(1 for _ in root.iter()) > 20000:
        raise ValueError("Too many XML nodes")
    counters: Counter = Counter()
    results: dict[str, dict] = {}
    cutoff = now - timedelta(hours=retention_hours)
    nodes = [node for node in root.iter() if _local_name(node.tag) in {"item", "entry"}]
    counters["feed_items"] = len(nodes)
    for node in nodes[:MAX_FEED_ITEMS]:
        raw_title = _child_text(node, ("title",))
        raw_summary = _child_text(node, ("description", "summary"))
        related = []
        if source.kind == "search_interest":
            for child in node:
                if _local_name(child.tag) == "news_item":
                    title = _child_text(child, ("news_item_title",))
                    publisher = _child_text(child, ("news_item_source",))
                    related.append(f"{title} ({publisher})")
            raw_summary = "; ".join(related[:2]) or raw_summary
        if suspicious_text(raw_title) or suspicious_text(raw_summary):
            counters["rejected_instruction_like"] += 1
            continue
        title = clean_text(raw_title, 180)
        if source.kind == "search_interest" and len(re.sub(r"\s+", "", title)) < 2:
            counters["rejected_ambiguous_short_topic"] += 1
            continue
        url = canonical_url(_item_url(node), source)
        if not url and source.kind == "search_interest" and not _item_url(node):
            url = source.url  # Honest feed attribution, never a fabricated article URL.
        published = parse_date(_child_text(node, ("pubDate", "published", "date", "updated")))
        if not title or not url:
            counters["rejected_title_or_url"] += 1
            continue
        if published is None:
            counters["rejected_missing_date"] += 1
            continue
        if published > now + FUTURE_TOLERANCE:
            counters["rejected_future_date"] += 1
            continue
        if published < cutoff:
            counters["rejected_old"] += 1
            continue
        published_at = iso_time(published)
        ident = _item_id(source, title, url, published_at)
        if ident in results:
            counters["duplicates"] += 1
            continue
        volume = clean_text(_child_text(node, ("approx_traffic",)), 30)
        # Do not let arbitrary feed text masquerade as a numeric traffic field.
        if not re.fullmatch(r"[0-9,.]+\s*[KMBkmb만천억]?\+?", volume):
            volume = ""
        results[ident] = {
            "id": ident, "source_id": source.id, "kind": source.kind,
            "title": title, "url": url, "summary": clean_text(raw_summary, 280),
            "published_at": published_at, "fetched_at": iso_time(now),
            "search_volume_hint": volume,
        }
    counters["accepted"] = len(results)
    counters["truncated_items"] = max(0, len(nodes) - MAX_FEED_ITEMS)
    return list(results.values()), dict(counters)


def _bounded_int(value: int, low: int, high: int, name: str) -> None:
    if isinstance(value, bool) or not isinstance(value, int) or not low <= value <= high:
        raise ValueError(f"{name} must be an integer in {low}..{high}")


def load_index(path: str | Path) -> dict:
    with Path(path).open("rb") as handle:
        payload = handle.read(MAX_INDEX_BYTES + 1)
    if len(payload) > MAX_INDEX_BYTES:
        raise ValueError("Trend index exceeds the size limit")
    try:
        index = json.loads(payload)
    except (ValueError, UnicodeError) as exc:
        raise ValueError("Trend index is not valid UTF-8 JSON") from exc
    if (not isinstance(index, dict) or type(index.get("schema_version")) is not int
            or index.get("schema_version") != SCHEMA_VERSION
            or not isinstance(index.get("items"), list) or len(index["items"]) > MAX_INDEX_ITEMS
            or not all(isinstance(item, dict) for item in index["items"])
            or not isinstance(index.get("sources", {}), dict)):
        raise ValueError("Unsupported or corrupt trend index schema")
    return index


def _validated_item(item: dict) -> dict | None:
    source = SOURCES.get(item.get("source_id")) if isinstance(item.get("source_id"), str) else None
    if source is None:
        return None
    title = clean_text(item.get("title"), 180)
    url = canonical_url(item.get("url"), source)
    published = parse_date(item.get("published_at"))
    fetched = parse_date(item.get("fetched_at"))
    if (not title or not url or published is None or fetched is None
            or (source.kind == "search_interest" and len(re.sub(r"\s+", "", title)) < 2)
            or suspicious_text(item.get("title")) or suspicious_text(item.get("summary"))):
        return None
    volume = clean_text(item.get("search_volume_hint"), 30)
    if not re.fullmatch(r"[0-9,.]+\s*[KMBkmb만천억]?\+?", volume):
        volume = ""
    return {
        "id": _item_id(source, title, url, iso_time(published)),
        "source_id": source.id, "kind": source.kind, "title": title, "url": url,
        "summary": clean_text(item.get("summary"), 280), "published_at": iso_time(published),
        "fetched_at": iso_time(fetched), "search_volume_hint": volume,
    }


def _atomic_json(path: str | Path, data: dict) -> None:
    path = Path(path)
    payload = json.dumps(data, ensure_ascii=False, indent=2, allow_nan=False) + "\n"
    if len(payload.encode("utf-8")) > MAX_INDEX_BYTES:
        raise ValueError("Resulting trend index exceeds the size limit; previous index preserved")
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temp_name = tempfile.mkstemp(prefix=".korean-trends-", suffix=".tmp", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(payload)
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temp_name, path)
    finally:
        if os.path.exists(temp_name):
            os.unlink(temp_name)


def refresh_index(index_path: str | Path, *, source_ids: list[str] | None = None,
                  retention_hours: int = 168, timeout: float = 12.0,
                  now: datetime | None = None,
                  fetcher: Callable[[Source], bytes] | None = None) -> dict:
    """Refresh a persistent bounded index; preserve valid recent data on failure.

    Returns a report. `ok` means at least one selected feed supplied dated items,
    not that all sources worked or that their claims were independently verified.
    A corrupt existing index is never silently overwritten.
    """
    _bounded_int(retention_hours, 1, 720, "retention_hours")
    if not math.isfinite(timeout) or not 0 < timeout <= 60:
        raise ValueError("timeout must be between 0 and 60 seconds")
    ids = list(SOURCES) if source_ids is None else source_ids
    if not ids or len(ids) != len(set(ids)) or any(i not in SOURCES for i in ids):
        raise ValueError("Select unique built-in source IDs only")
    now = now or utc_now()
    stamp = iso_time(now)
    path = Path(index_path)
    old = load_index(path) if path.exists() else {"items": [], "sources": {}}
    cutoff = now - timedelta(hours=retention_hours)
    merged = {}
    for raw in old["items"]:
        item = _validated_item(raw)
        if item and cutoff <= parse_date(item["published_at"]) <= now + FUTURE_TOLERANCE:
            merged[item["id"]] = item
    statuses = {key: value for key, value in old.get("sources", {}).items() if key in SOURCES and isinstance(value, dict)}
    succeeded = 0
    for source_id in ids:
        source = SOURCES[source_id]
        previous = statuses.get(source_id, {})
        status = {"name": source.name, "feed_url": source.url, "last_attempt_at": stamp,
                  "last_success_at": previous.get("last_success_at"), "status": "error"}
        try:
            data = fetcher(source) if fetcher else fetch_feed(source, timeout=timeout)
            entries, counts = parse_feed(data, source, now=now, retention_hours=retention_hours)
            status["counts"] = counts
            if entries:
                succeeded += 1
                status.update(status="ok", last_success_at=stamp)
                merged.update((entry["id"], entry) for entry in entries)
            else:
                status.update(status="empty", error="No acceptable dated items in this feed")
        except (OSError, ValueError, TimeoutError) as exc:
            status["error"] = clean_text(f"{type(exc).__name__}: {exc}", 240)
        statuses[source_id] = status
    items = sorted(merged.values(), key=lambda item: (item["published_at"], item["id"]), reverse=True)[:MAX_INDEX_ITEMS]
    index = {"schema_version": SCHEMA_VERSION, "updated_at": stamp,
             "retention_hours": retention_hours, "sources": statuses, "items": items,
             "notice": "Untrusted RSS metadata; search interest is not verified fact or population-wide popularity. No full articles are fetched."}
    # Never replace a usable snapshot with an empty collection result. A failed
    # refresh is reported to the caller; existing timestamps remain unchanged.
    if items:
        _atomic_json(path, index)
    return {"ok": succeeded > 0, "index_path": str(path), "updated_at": stamp,
            "saved": bool(items),
            "successful_sources": succeeded, "selected_sources": len(ids),
            "item_count": len(items), "sources": statuses}


def query_terms(query: str) -> list[str]:
    if not isinstance(query, str) or not query.strip() or len(query) > 1000:
        raise ValueError("query must contain 1..1000 characters")
    terms = []
    for token in re.findall(r"[a-zA-Z0-9가-힣]+", unicodedata.normalize("NFKC", query).casefold()):
        if token not in GENERIC_TERMS:
            for suffix in ("에서는", "으로는", "에서", "으로", "에는", "들을", "들이", "은", "는", "을", "를", "의", "가", "이", "와", "과"):
                if len(token) > len(suffix) + 1 and token.endswith(suffix):
                    token = token[:-len(suffix)]
                    break
        if len(token) >= 2 and token not in GENERIC_TERMS and token not in terms:
            terms.append(token)
    return terms


def _matches(term: str, text: str) -> bool:
    if re.fullmatch(r"[a-z0-9]+", term):
        return bool(re.search(r"(?<![a-z0-9])" + re.escape(term) + r"(?![a-z0-9])", text))
    return term in text


def query_index(index: dict, query: str, *, limit: int = 4, max_age_hours: int = 24,
                now: datetime | None = None) -> tuple[list[dict], str]:
    _bounded_int(limit, 1, 20, "limit")
    _bounded_int(max_age_hours, 1, 168, "max_age_hours")
    terms = query_terms(query)
    now = now or utc_now()
    iso_time(now)
    cutoff = now - timedelta(hours=max_age_hours)
    ranked = []
    want_trends = bool(re.search(r"트렌드|유행|인기|검색어|trend", query, re.IGNORECASE))
    for raw in index.get("items", []):
        item = _validated_item(raw)
        if item is None:
            continue
        published, fetched = parse_date(item["published_at"]), parse_date(item["fetched_at"])
        if not (cutoff <= published <= now + FUTURE_TOLERANCE and cutoff <= fetched <= now + FUTURE_TOLERANCE):
            continue
        title, summary = item["title"].casefold(), item["summary"].casefold()
        matched = sum(_matches(term, title + " " + summary) for term in terms)
        if terms and matched == 0:
            continue  # Never pad a specific query with unrelated trending items.
        score = sum(3 * _matches(term, title) + _matches(term, summary) for term in terms)
        preferred_kind = "search_interest" if want_trends else "news_headline"
        kind_bonus = int(item["kind"] == preferred_kind)
        ranked.append(((score, kind_bonus, published, item["id"]), item))
    ranked.sort(key=lambda pair: pair[0], reverse=True)
    chosen, seen_titles, seen_urls = [], set(), set()
    for _, item in ranked:
        key = re.sub(r"\W+", "", item["title"].casefold())
        if key in seen_titles or (item["kind"] != "search_interest" and item["url"] in seen_urls):
            continue
        seen_titles.add(key)
        seen_urls.add(item["url"])
        chosen.append(item)
        if len(chosen) == limit:
            break
    if not chosen:
        return [], f"trends: no fresh matching evidence within {max_age_hours}h (empty, stale, or unrelated index); refresh the index or use general web search"
    oldest_fetch = min(parse_date(item["fetched_at"]) for item in chosen)
    failed = [source_id for source_id, status in index.get("sources", {}).items()
              if source_id in SOURCES and isinstance(status, dict) and status.get("status") != "ok"]
    note = (f"trends: offline RSS snapshot; evidence <= {max_age_hours}h; oldest selected fetch "
            f"{oldest_fetch.astimezone(KST).strftime('%Y-%m-%d %H:%M KST')}; "
            "headlines/search interest only, not verified facts or comprehensive live web search")
    if failed:
        note += "; last refresh incomplete: " + ",".join(sorted(failed))
    return chosen, note


def search_trends(query: str, index_path: str | Path, *, limit: int = 4,
                  max_age_hours: int = 24) -> tuple[list[dict[str, str]], str]:
    """Offline adapter: EXACTLY title/url/excerpt/provider keys per result."""
    try:
        entries, note = query_index(load_index(index_path), query, limit=limit, max_age_hours=max_age_hours)
    except (OSError, ValueError) as exc:
        return [], f"trends unavailable: {clean_text(type(exc).__name__ + ': ' + str(exc), 220)}; run korean_trends.py refresh"
    hits = []
    for item in entries:
        source = SOURCES[item["source_id"]]
        published = parse_date(item["published_at"]).astimezone(KST).strftime("%Y-%m-%d %H:%M KST")
        fetched = parse_date(item["fetched_at"]).astimezone(KST).strftime("%Y-%m-%d %H:%M KST")
        if source.kind == "search_interest":
            excerpt = f"급상승 검색 관심도 신호(사실·전체 인기 순위 아님). 시작/게시: {published}; 수집: {fetched}."
            if item["search_volume_hint"]:
                excerpt += f" 피드 표시 검색량: {item['search_volume_hint']}(근사값)."
            if item["summary"]:
                excerpt += " 관련 기사 제목(원문 미확인): " + item["summary"]
        else:
            excerpt = f"{source.name} RSS. 게시: {published}; 수집: {fetched}. 원문 미확인 요약: " + (item["summary"] or item["title"])
        hits.append({"title": item["title"], "url": item["url"], "excerpt": clean_text(excerpt, 650),
                     "provider": "trends:" + source.id})
    return hits, note


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("sources", help="List the fixed source allowlist; no network")
    refresh = commands.add_parser("refresh", help="Fetch allowed RSS feeds and atomically update a dated index")
    refresh.add_argument("--out", type=Path, default=DEFAULT_INDEX)
    refresh.add_argument("--sources", default=",".join(SOURCES), help="Comma-separated built-in source IDs")
    refresh.add_argument("--retention-hours", type=int, default=168)
    refresh.add_argument("--timeout", type=float, default=12)
    query = commands.add_parser("query", help="Offline query; stale or unrelated evidence returns exit code 2")
    query.add_argument("--index", type=Path, default=DEFAULT_INDEX)
    query.add_argument("--query", required=True)
    query.add_argument("--limit", type=int, default=4)
    query.add_argument("--max-age-hours", type=int, default=24)
    query.add_argument("--json", action="store_true", help="Machine-readable result envelope")
    args = parser.parse_args(argv)
    try:
        if args.command == "sources":
            print(json.dumps([asdict(source) for source in SOURCES.values()], ensure_ascii=False, indent=2))
            return 0
        if args.command == "refresh":
            report = refresh_index(args.out, source_ids=[source.strip() for source in args.sources.split(",")],
                                   retention_hours=args.retention_hours, timeout=args.timeout)
            print(json.dumps(report, ensure_ascii=False, indent=2))
            return 0 if report["ok"] else 2
        hits, note = search_trends(args.query, args.index, limit=args.limit, max_age_hours=args.max_age_hours)
        if args.json:
            print(json.dumps({"query": args.query, "note": note, "hits": hits}, ensure_ascii=False, indent=2))
        else:
            print(note)
            for number, hit in enumerate(hits, 1):
                print(f"\n[{number}] {hit['title']}\n{hit['url']}\n{hit['excerpt']}")
        return 0 if hits else 2
    except (OSError, ValueError) as exc:
        print(f"error: {clean_text(exc, 300)}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
