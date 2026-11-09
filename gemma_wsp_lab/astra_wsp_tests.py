#!/usr/bin/env python3
"""Test the experimental scorer and independently recompute math golds."""
import itertools
import json
import pathlib
import unittest

from astra_wsp_benchmark import grade,lambda_child


class PilotTests(unittest.TestCase):
    def test_gold_math(self):
        dev=[487*263,sum((i%6==0) != (i%10==0) for i in range(1,201)),"2/5",pow(7,103,13),
             (3**6+1)//2,len({p for p in itertools.permutations("BANANA") if "AA" not in "".join(p)}),
             (5*5-2*3)**2-2*3**2,(25**2-337)//2]
        hold=[739*186,sum((i%8==0) != (i%12==0) for i in range(1,301)),"1/2",pow(3,77,17),
              6*2**7-3,len({p for p in itertools.permutations("AABBC") if "AA" not in "".join(p)}),
              (7*7-2*2)**2-2*2**2,(35**2-25**2)//2]
        for name,expected in [("dev",dev),("holdout",hold)]:
            rows=[json.loads(s) for s in (pathlib.Path(__file__).parent/"benchmark"/f"math_code_{name}.jsonl").read_text().splitlines()]
            self.assertEqual([r["rule"]["expected"] for r in rows if r["domain"]=="math"],list(map(str,expected)))

    def test_lambda_pass(self):
        rule={"type":"lambda","tests":[{"args":[[3,1,3]],"expected":[3,1]}]}
        self.assertTrue(grade("lambda xs: list(dict.fromkeys(xs))",rule)["correct"])

    def test_lambda_bad(self):
        rule={"type":"lambda","tests":[{"args":[0],"expected":False}]}
        self.assertFalse(grade("lambda n: True",rule)["correct"])
        self.assertFalse(grade("lambda n: 0",rule)["correct"])

    def test_no_imports_or_private_attributes(self):
        rule={"type":"lambda","tests":[{"args":[1],"expected":1}]}
        for text in ["lambda n: __import__('os').system('true')","lambda n: n.__class__", "lambda n: open('x')"]:
            self.assertFalse(grade(text,rule)["correct"])

    def test_no_explanations(self):
        self.assertFalse(grade("The answer is 3",{"type":"exact","expected":"3"})["correct"])


if __name__=="__main__":
    unittest.main()
