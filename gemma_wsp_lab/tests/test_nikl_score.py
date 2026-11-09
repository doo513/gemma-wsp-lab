import unittest

from nikl_score import semantic_choice


class ScoreChoices(unittest.TestCase):
    def test_leading_answer(self):
        self.assertEqual(semantic_choice(" B: 내일 연락할게."), "B")
        self.assertEqual(semantic_choice("A가 표준어입니다."), "A")
        self.assertEqual(semantic_choice("A"), "A")

    def test_ambiguous_answer_rejected(self):
        self.assertIsNone(semantic_choice("Answer is A"))
        self.assertIsNone(semantic_choice("A/B"))
        self.assertIsNone(semantic_choice("Both A and B"))
        self.assertIsNone(semantic_choice("A가 아니라 B가 맞아요."))


if __name__ == "__main__":
    unittest.main()
