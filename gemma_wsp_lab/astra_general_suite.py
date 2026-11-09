#!/usr/bin/env python3
"""Freeze a small procedural, oracle-checked four-domain WSP pilot.

Not a standardized or population-representative reasoning benchmark. Development
and holdout share task families but have different instances. Holdout outputs
must not be queried until the candidate is fixed. The executable code is authored
here, never supplied by the model; model answers are only parsed as literals.
"""
from __future__ import annotations

import argparse
import contextlib
import hashlib
import io
import itertools
import json
import pathlib
from fractions import Fraction

DOMAINS = ("logic", "quant", "code", "causal")


def build(split):
    h = split == "holdout"
    rows = []

    def add(domain, family, question, answer, oracle, kind="exact"):
        i = 1 + sum(r["domain"] == domain for r in rows)
        rows.append({"id": f"{domain}-{split}-{i:02d}", "domain": domain,
                     "family": family, "question": question,
                     "rule": {"type": kind, "expected": str(answer)}, "oracle": oracle})

    names = ["Ada", "Bea", "Cleo", "Dion", "Eli"] if not h else ["Faye", "Gus", "Hana", "Ivo", "Jia"]
    a, b, c, d, e = names
    perms = list(itertools.permutations(names))
    valid = [p for p in perms if p.index(a) < p.index(c) < p.index(e)
             and p.index(b) + 1 == p.index(d) and p.index(d) < p.index(c)]
    assert len(valid) == 2
    add("logic", "ordering_count", f"Five people {', '.join(names)} stand in a row. {a} is before {c}, who is before {e}. {b} is immediately before {d}, and {d} is before {c}. How many orders satisfy all rules? Return only the integer.",
        len(valid), {"method": "enumerate all 5! orders", "solutions": valid})
    valid = [p for p in perms if p[0] == a and p[-1] == e and p.index(b) < p.index(c) and abs(p.index(c)-p.index(d)) != 1]
    # This problem intentionally has a uniquely determined second position.
    assert len(valid) == 1
    add("logic", "position_constraints", f"{', '.join(names)} occupy positions 1 through 5, one each. {a} is first, {e} is last, {b} is before {c}, and {c} is not next to {d}. Who is second? Return only the name.",
        valid[0][1], {"method": "enumerate permutations", "solutions": valid})
    n = 5 if not h else 6
    edges = [(0, 2), (1, 2), (2, 3)] + ([(3, 5)] if h else [])
    orders = [p for p in itertools.permutations(range(n)) if all(p.index(x) < p.index(y) for x, y in edges)]
    labels = [chr(65+i) for i in range(n)]
    add("logic", "topological_count", f"Tasks {', '.join(labels)} are each done once in a linear order. The only precedence constraints are {', '.join(labels[x]+' before '+labels[y] for x,y in edges)}. How many valid orders exist? Return only the integer.",
        len(orders), {"method": "enumerate all orders", "count": len(orders)})
    relation = "exactly one" if not h else "exactly two"
    target_count = 1 if not h else 2
    solutions = [v for v in itertools.product((False, True), repeat=4)
                 if sum(v) == target_count and (not v[0] or v[1]) and (not v[2] or not v[3])]
    add("logic", "truth_assignment_count", f"Boolean variables P, Q, R, S obey: {relation} of them is true; if P then Q; if R then not S. How many truth assignments satisfy all three rules? Return only the integer.",
        len(solutions), {"method": "enumerate all 16 assignments", "solutions": solutions})
    query = "Nora" if not h else "Omar"
    answer = "Yes" if not h else "No"
    add("logic", "open_world_entailment", f"Use only these facts and rules: Nora is a dax. Every dax is a wug. No wug is a zed. Omar is not a zed. Does it logically follow that {query} is a wug? Return only Yes or No; lack of entailment counts as No.",
        answer, {"method": "Horn closure; absence of converse inference", "entailed_wugs": ["Nora"]})
    status = "false" if not h else "true"
    values = [v for v in itertools.product((False, True), repeat=3)
              if (v[0] != v[1]) and (v[1] == v[2]) and v[2] == h]
    assert len(values) == 1
    add("logic", "xor_chain", f"Exactly one of P and Q is true. Q has the same truth value as R. R is {status}. Is P true? Return only Yes or No.",
        "Yes" if values[0][0] else "No", {"method": "truth-table enumeration", "solutions": values})
    # Conditional syllogism must not license affirming the consequent.
    q = "the backup did not run" if not h else "the alarm did not sound"
    add("logic", "conditional_entailment", f"If the backup runs, the alarm sounds. If the alarm sounds, the light is on. The light is off. Does it follow that {q}? Return only Yes or No.",
        "Yes", {"method": "contrapositive of chain", "note": "Both queried propositions must be false"})
    machines = ["red", "blue", "green"] if not h else ["silver", "gold", "black"]
    x, y, z = machines
    # Exactly one of three statements holds; enumerate which machine failed.
    truths = {m: [m != x, m == z, m != z] for m in machines}
    possible = [m for m, ts in truths.items() if sum(ts) == 1]
    assert possible == [x]
    add("logic", "exactly_one_truth", f"Exactly one of the {x}, {y}, {z} machines failed. Three statements are made: (1) The {x} machine did not fail. (2) The {z} machine failed. (3) The {z} machine did not fail. Exactly one statement is true. Which machine failed? Return only its color.",
        possible[0], {"method": "enumerate three failure possibilities", "truth_table": truths})

    aa, bb = (317, 246) if not h else (428, 173)
    add("quant", "integer_multiplication", f"Compute {aa} * {bb}. Return only the integer.", aa*bb,
        {"method": "Python integer multiplication", "operands": [aa, bb]})
    stop, u, v = (240, 8, 12) if not h else (350, 10, 14)
    count = sum((i % u == 0) != (i % v == 0) for i in range(1, stop+1))
    add("quant", "exclusive_divisibility", f"How many integers from 1 through {stop} inclusive are divisible by {u} or {v}, but not both? Return only the integer.",
        count, {"method": "exhaustive integer count"})
    total, face = (9, 6) if not h else (7, 5)
    pairs = [(i, j) for i in range(1, 7) for j in range(1, 7) if i+j == total]
    prob = Fraction(sum(face in pair for pair in pairs), len(pairs))
    add("quant", "conditional_probability", f"A fair six-sided die is rolled twice. Given that the sum is {total}, what is the probability that at least one roll is {face}? Return only a reduced fraction a/b.",
        str(prob), {"method": "enumerate equally likely ordered die pairs", "conditioned_pairs": pairs})
    base, power, modulus = (5, 117, 17) if not h else (3, 82, 19)
    add("quant", "modular_power", f"What is the remainder of {base}^{power} divided by {modulus}? Return only the integer.",
        pow(base, power, modulus), {"method": "Python exact modular exponentiation"})
    start, mul, sub, steps = (3, 2, 1, 6) if not h else (1, 3, -2, 5)
    seq = [start]
    for _ in range(steps): seq.append(mul*seq[-1]-sub)
    sign = f"- {sub}" if sub >= 0 else f"+ {-sub}"
    add("quant", "recurrence", f"Let a_0={start} and a_(n+1)={mul}*a_n {sign}. What is a_{steps}? Return only the integer.",
        seq[-1], {"method": "iterate exact recurrence", "sequence": seq})
    word = "ABBCCC" if not h else "AABBCD"
    letter = "C" if not h else "A"
    arrangements = set(itertools.permutations(word))
    count = sum(all(not (p[i] == p[i+1] == letter) for i in range(len(p)-1)) for p in arrangements)
    add("quant", "multiset_spacing", f"How many distinct arrangements of the letters {word} have no two {letter} letters adjacent? Return only the integer.",
        count, {"method": "enumerate unique multiset permutations", "total_distinct": len(arrangements)})
    vol1, pct1, vol2, pct2 = (120, 15, 80, 40) if not h else (150, 12, 50, 28)
    result = Fraction(vol1*pct1+vol2*pct2, vol1+vol2)
    assert result.denominator == 1
    add("quant", "mixture", f"Mix {vol1} mL of a {pct1}% solution with {vol2} mL of a {pct2}% solution. Assume volumes add. What is the resulting percentage? Return only the number, without a percent sign.",
        result.numerator, {"method": "exact weighted concentration"})
    t1, t2 = (6, 9) if not h else (8, 12)
    combined = 1/(Fraction(1,t1)+Fraction(1,t2))
    add("quant", "combined_rates", f"Pump A fills a tank in {t1} hours, and pump B fills it in {t2} hours. Both run at constant rates together from empty. How many hours to fill the tank? Return only a reduced fraction a/b.",
        str(combined), {"method": "exact rational reciprocal of summed rates"})

    programs = [
        ("branching_loop", f"x = {2 if not h else 3}\nfor i in range(1, {6 if not h else 7}):\n    if i % 2:\n        x += i\n    else:\n        x *= 2\nprint(x)"),
        ("list_aliasing", f"a = [{1 if not h else 2}, 3]\nb = [a, a[:]]\na.append({4 if not h else 5})\nb[1][0] = 9\nprint(b)"),
        ("slice_assignment", f"a = list(range({7 if not h else 8}))\na[1:5:2] = [8, 9]\nprint(a[::-2])"),
        ("nested_loop", f"s = 0\nfor i in range({1 if not h else 2}, {5 if not h else 6}):\n    for j in range(i):\n        if (i + j) % 2 == 0:\n            s += i - j\nprint(s)"),
        ("recursion", f"def f(n):\n    if n < 2:\n        return n + 1\n    return f(n-1) + 2*f(n-2)\nprint(f({5 if not h else 6}))"),
        ("dictionary_update", f"d = {{}}\nfor x in {[2,1,2,3,1,2] if not h else [4,2,4,2,3,4,3]}:\n    d[x] = d.get(x, 0) + x\nprint(sorted(d.items()))"),
        ("while_continue", f"x, s = {17 if not h else 23}, 0\nwhile x > 0:\n    x -= 3\n    if x % 2 == 0:\n        continue\n    s += x\nprint(s)"),
        ("comprehension", f"a = {[3,1,4,1,5] if not h else [2,7,1,8,2]}\nprint([sum(a[:i]) - a[i] for i in range(len(a)) if i % 2 == 0])"),
    ]
    for family, source in programs:
        buffer = io.StringIO()
        with contextlib.redirect_stdout(buffer): exec(compile(source, "<authored-gold>", "exec"), {})
        answer = buffer.getvalue().strip()
        add("code", family, "What does this Python 3 program print? Return only the printed value, with no explanation.\n\n"+source,
            answer, {"method": "execute only this authored program", "source": source}, "literal")

    # Explicit deterministic structural equations; no unspoken real-world assumptions.
    uu, xx = (1, 0) if not h else (0, 1)
    add("causal", "confounded_intervention", f"Binary variables obey U={uu}, X=U, Y=X AND U. Intervene to set X={xx}, replacing its equation while keeping U fixed. What is Y? Return only 0 or 1.",
        int(bool(xx and uu)), {"method": "replace X equation then evaluate Y"})
    add("causal", "mediator_intervention", f"A switch S={1 if not h else 0}, a relay R=S, and a lamp L=R. Intervene to set R={0 if not h else 1}, replacing the relay equation. What is L? Return only 0 or 1.",
        0 if not h else 1, {"method": "replace mediator equation; upstream value irrelevant"})
    observed = 0 if not h else 1
    # Holdout changes OR to AND so the inference remains uniquely determined.
    op = "OR" if not h else "AND"
    output = 1 if not h else 0
    inferred = 1 if not h else 0
    add("causal", "selection_evidence", f"Binary causes A and B feed C=A {op} B. You observe C={output} and A={observed}. What must B be? Return only 0 or 1.",
        inferred, {"method": "enumerate Boolean equation conditional on observations"})
    add("causal", "redundant_cause_counterfactual", f"Two independent working power supplies A=1 and B=1 power a device. The device runs if {'at least one supply works' if not h else 'both supplies work'}. Counterfactually disable A but leave B unchanged. Does the device run? Return only Yes or No.",
        "Yes" if not h else "No", {"method": "OR versus AND counterfactual"})
    add("causal", "confounding_identifiability", "On hot days, both ice cream sales and electricity use rise. These observations alone prove that buying ice cream causes higher electricity use. Is that conclusion logically justified? Return only Yes or No." if not h else "Students who attend optional tutoring score higher on exams. Attendance was not randomized, and prior ability was not measured. Do these observations alone prove that tutoring caused the score difference? Return only Yes or No.",
        "No", {"method": "observational association does not identify causal effect without assumptions"})
    # Balanced positions: correct answer A on development, D on holdout.
    options = ["Randomly assign otherwise comparable plants to the two fertilizers.", "Use fertilizer X only on the healthiest plants.", "Compare X in summer with Y in winter.", "Let growers choose a fertilizer based on plant health."]
    if h: options = options[1:] + options[:1]
    add("causal", "experimental_design", "Which design best isolates the causal effect of fertilizer X versus Y on plant growth?\n"+"\n".join(f"{chr(65+i)}. {s}" for i,s in enumerate(options))+"\nReturn only A, B, C, or D.",
        "A" if not h else "D", {"method": "random assignment blocks systematic treatment-selection confounding"})
    location = "drawer" if not h else "cupboard"
    destination = "shelf" if not h else "desk"
    add("causal", "false_belief", f"Mira puts a key in the {location}, then leaves the room. While she is away, Leo moves the key to the {destination}. Mira cannot see or hear this and receives no messages. Where will Mira first look for the key, based on her belief? Return only the location noun.",
        location, {"method": "agent belief updates only from observations; move unobserved"})
    # Intervention differs from observation in the same confounded system.
    forced = 1 if not h else 0
    natural = 0 if not h else 1
    add("causal", "intervention_vs_observation", f"Let U={natural}, X=U, and Y=U. X does not occur in the equation for Y. Force X to {forced} without changing U. What is Y? Return only 0 or 1.",
        natural, {"method": "intervention on X has no directed path to Y"})
    assert len(rows) == 32
    assert all(sum(r["domain"] == domain for r in rows) == 8 for domain in DOMAINS)
    return rows


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--outdir", type=pathlib.Path, required=True)
    args = p.parse_args()
    args.outdir.mkdir(parents=True, exist_ok=True)
    for split in ("dev", "holdout"):
        path = args.outdir / f"{split}.jsonl"
        if path.exists(): raise ValueError("Refusing to replace a frozen suite")
        data = "".join(json.dumps(row, sort_keys=True)+"\n" for row in build(split))
        path.write_text(data)
        print(json.dumps({"split": split, "cases": 32, "sha256": hashlib.sha256(data.encode()).hexdigest()}))


if __name__ == "__main__": main()
