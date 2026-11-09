#!/usr/bin/env python3
"""Oracle, scoring and causal-gate tests; never loads model weights."""
import unittest
import numpy as np
from astra_general_suite import build, DOMAINS
from astra_general_benchmark import grade
from astra_general_activation import causal_gate, matched_control, summarize_causal


class GeneralPilotTests(unittest.TestCase):
    def test_frozen_shape_and_distinct_instances(self):
        dev, holdout = build("dev"), build("holdout")
        self.assertEqual(len(dev), 32); self.assertEqual(len(holdout), 32)
        self.assertEqual(len({r["id"] for r in dev+holdout}), 64)
        self.assertFalse({r["question"] for r in dev} & {r["question"] for r in holdout})
        for suite in (dev,holdout):
            self.assertTrue(all(sum(r["domain"] == d for r in suite) == 8 for d in DOMAINS))
            self.assertEqual(len({r["family"] for r in suite}),32)

    def test_all_gold_answers_score(self):
        for row in build("dev")+build("holdout"):
            self.assertTrue(grade(row["rule"]["expected"],row["rule"])["correct"],row["id"])
            self.assertFalse(grade("This is not the requested answer",row["rule"])["correct"],row["id"])

    def test_independent_spot_checks(self):
        dev={r["id"]:r["rule"]["expected"] for r in build("dev")}
        hold={r["id"]:r["rule"]["expected"] for r in build("holdout")}
        for key,expected in {"logic-dev-01":"2","logic-dev-02":"Dion","logic-dev-04":"3",
                             "logic-dev-05":"Yes","logic-dev-06":"Yes","logic-dev-07":"Yes",
                             "logic-dev-08":"red","quant-dev-01":"77982","quant-dev-02":"30",
                             "quant-dev-03":"1/2","quant-dev-05":"129","quant-dev-07":"25",
                             "quant-dev-08":"18/5","code-dev-02":"[[1, 3, 4], [9, 3]]",
                             "code-dev-03":"[6, 4, 2, 0]","causal-dev-01":"0",
                             "causal-dev-03":"1","causal-dev-04":"Yes","causal-dev-08":"0"}.items():
            self.assertEqual(dev[key],expected,key)
        for key,expected in {"logic-holdout-05":"No","logic-holdout-06":"No","quant-holdout-01":"74044",
                             "quant-holdout-03":"1/3","quant-holdout-05":"485","quant-holdout-07":"16",
                             "quant-holdout-08":"24/5","causal-holdout-01":"0","causal-holdout-03":"0",
                             "causal-holdout-04":"No","causal-holdout-06":"D","causal-holdout-08":"1"}.items():
            self.assertEqual(hold[key],expected,key)

    def test_literal_grading_does_not_execute(self):
        rule={"type":"literal","expected":"[1, 2]"}
        self.assertTrue(grade("[1,2]",rule)["correct"])
        self.assertFalse(grade("__import__('os').getcwd()",rule)["correct"])
        self.assertFalse(grade("(1,2)",rule)["correct"])
        self.assertFalse(grade("True",{"type":"literal","expected":"1"})["correct"])
        self.assertFalse(grade("25%",{"type":"exact","expected":"25"})["correct"])

    def test_control_is_disjoint_and_matched(self):
        selected=[1,3]; norms=np.array([1.01,1.,2.01,2.,3.])
        control,ratios=matched_control(selected,norms)
        self.assertEqual(control,[0,2]); self.assertLess(max(abs(r-1) for r in ratios),0.011)

    def test_causal_gate_rejects_margins_and_single_domain(self):
        s={"server_failed_fix_ids":[],"fixed_domains":[],"lost_ids":[],"net_discrete_fixes":0}
        self.assertFalse(causal_gate(s))
        s.update(server_failed_fix_ids=["a","b"],fixed_domains=["quant"],net_discrete_fixes=2)
        self.assertFalse(causal_gate(s))
        s["fixed_domains"]=["quant","logic"]; self.assertTrue(causal_gate(s))
        s["lost_ids"]=["c"]; self.assertFalse(causal_gate(s))


if __name__ == "__main__": unittest.main()
