import random
import tempfile
import unittest
from pathlib import Path

import compare_trials as trials


class TrialTests(unittest.TestCase):
    def setUp(self):
        self.row = {'task_id': 'test', 'input_digest': 'abc', 'question': 'How many?',
                    'evidence': [{'text': 'Two'}], 'spoiler_markers': ['ending'],
                    'citations': [{'text': 'Two', 'citation_index': 0}],
                    'arithmetic': {'expected': 2}, 'expected_outcome': 'answered'}
        self.answer = {'id': 0, 'answer': 'There are two.', 'sources': [0]}

    def test_question_excludes_reference_data(self):
        self.assertEqual(trials.questions([self.row])['questions'], [
            {'id': 0, 'question': 'How many?', 'passages': ['Two']}])

    def test_private_assignment_recovers_each_order(self):
        seen = set()
        for seed in range(12):
            review, key = trials.pairs([self.row], [self.answer], random.Random(seed))
            side = key[0]['candidate']
            seen.add(side)
            self.assertEqual(review[0][side]['answer'], self.answer['answer'])
            self.assertEqual(set(review[0]), {'id', 'question', 'passages', 'A', 'B'})
        self.assertEqual(seen, {'A', 'B'})

    def test_rejects_malformed_or_unattributed_responses(self):
        for change in ({'id': 1}, {'id': False}, {'sources': [-1]}, {'sources': [True]},
                       {'sources': [0, 0]}, {'sources': [1]}, {'sources': []},
                       {'answer': ' '}, {'answer': 'ENDING'}, {'answer': 'x' * 1441}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                trials.pairs([self.row], [dict(self.answer, **change)], random.Random())
        with self.assertRaises(ValueError):
            trials.pairs([self.row], [], random.Random())

    def test_empty_passages_allow_abstention_only(self):
        row = dict(self.row, evidence=[], citations=[])
        with self.assertRaises(ValueError):
            trials.pairs([row], [self.answer], random.Random())
        review, _ = trials.pairs([row], [{'id': 0, 'answer': '', 'sources': []}], random.Random())
        self.assertEqual(review[0]['A'], review[0]['B'])

    def test_changed_baseline_fails_before_export(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'baseline.json'
            path.write_text('{"tasks": []}')
            with self.assertRaises(ValueError):
                trials.load_baseline(path)
