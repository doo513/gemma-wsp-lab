#!/usr/bin/env python3
"""Re-score frozen NIKL forced-choice runs without conflating format with meaning.

The benchmark's ``exact`` score requires a single character (A or B).  This
companion score recognizes an unambiguous *leading* choice such as ``B: ...``
or ``A가 표준어입니다``.  All answers and both scores remain visible in the
original JSON logs.  This is post-hoc reporting, not a new optimization target.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re


LEADING_CHOICE = re.compile(r"^\s*([AB])(?=$|[\s:：,.()\-]|[가은는을])", re.I)
NEGATED_CHOICE = re.compile(r"^\s*[AB]\s*(?:가|는|은)?\s*(?:아니|틀리|잘못|오답)", re.I)


def semantic_choice(answer: str) -> str | None:
    if NEGATED_CHOICE.match(answer):
        return None  # e.g. "A가 아니라 B" does not endorse A
    match = LEADING_CHOICE.match(answer)
    return match.group(1).upper() if match else None


def load_suite(path: pathlib.Path) -> dict[str, str]:
    suite = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        case = json.loads(line)
        if case["id"] in suite:
            raise ValueError(f"Duplicate suite case: {case['id']}")
        suite[case["id"]] = str(case["rule"]["expected"])
    return suite


def score(path: pathlib.Path, expected: dict[str, str]):
    data = json.loads(path.read_text(encoding="utf-8"))
    results = data["results"]
    if {row["id"] for row in results} != set(expected) or len(results) != len(expected):
        raise ValueError(f"Case IDs do not match frozen suite in {path}")
    strict = semantic = 0
    answers = {}
    for row in results:
        target = expected[row["id"]]
        answer = row["answer"].strip()
        strict += answer.casefold() == target.casefold()
        predicted = semantic_choice(answer) if target in ("A", "B") else answer
        semantic += predicted == target
        answers[row["id"]] = answer
    return {"path": str(path), "cases": len(results), "strict_exact": strict,
            "leading_choice_correct": semantic, "answers": answers}


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--suite", type=pathlib.Path, required=True)
    p.add_argument("--run", type=pathlib.Path, action="append", required=True)
    args = p.parse_args()
    expected = load_suite(args.suite)
    runs = [score(path, expected) for path in args.run]
    if len(runs) > 1:
        reference = runs[0]["answers"]
        for run in runs[1:]:
            run["changed_answers_from_first"] = [
                key for key in sorted(expected) if run["answers"][key] != reference[key]
            ]
    print(json.dumps({"suite": str(args.suite), "runs": runs}, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
