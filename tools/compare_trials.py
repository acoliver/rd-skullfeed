"""Prepare synthetic generation inputs and blinded pairs for the v1 extract trial."""
import argparse
import hashlib
import json
import random
from pathlib import Path

BASELINE_SHA256 = '0cc3e8cc89e7ac2affeb82e18bcb27b27525db4d8441bf73f00a76100cfa3567'
PROMPT = ('Answer each question in its language from its numbered passages alone. '
          'Report conflicting accounts without choosing one. Show calculations when applicable. '
          'Return one short paragraph (1440 characters maximum) and its zero-based source indices. '
          'If unsupported, return an empty answer and empty sources. Do not invent facts or references. '
          'Return a JSON array in input order, each item {"id":integer,"answer":string,"sources":[integer,...]}.')


def load_baseline(path):
    data = path.read_bytes()
    if hashlib.sha256(data).hexdigest() != BASELINE_SHA256:
        raise ValueError('Expected the unmodified v1 extract_baseline output')
    return json.loads(data)['tasks']


def questions(rows):
    return {'instructions': PROMPT, 'questions': [
        {'id': i, 'question': row['question'], 'passages': [e['text'] for e in row['evidence']]}
        for i, row in enumerate(rows)]}


def pairs(rows, responses, rng):
    if not isinstance(responses, list) or len(responses) != len(rows):
        raise ValueError('Expected one response per question')
    review, key = [], []
    for i, (row, item) in enumerate(zip(rows, responses)):
        if (not isinstance(item, dict) or set(item) != {'id', 'answer', 'sources'}
                or type(item['id']) is not int or item['id'] != i):
            raise ValueError(f'Invalid response or order at {i}')
        answer, sources = item['answer'], item['sources']
        evidence = [e['text'] for e in row['evidence']]
        if (not isinstance(answer, str) or len(answer) > 1440 or not isinstance(sources, list)
                or any(type(n) is not int or not 0 <= n < len(evidence) for n in sources)
                or len(set(sources)) != len(sources) or bool(answer.strip()) != bool(sources)):
            raise ValueError(f'Invalid answer or citation at {i}')
        if any(marker.casefold() in answer.casefold() for marker in row['spoiler_markers']):
            raise ValueError(f'Spoiler at {i}')
        extract = {'answer': ' '.join(c['text'] for c in row['citations']),
                   'sources': [c['citation_index'] for c in row['citations']]}
        options = [extract, {'answer': answer.strip(), 'sources': sources}]
        candidate = rng.randrange(2)
        if candidate == 0:
            options.reverse()
        review.append({'id': i, 'question': row['question'], 'passages': evidence,
                       'A': options[0], 'B': options[1]})
        key.append({'id': i, 'task_id': row['task_id'], 'input_digest': row['input_digest'],
                    'candidate': 'AB'[candidate]})
    return review, key


def save(path, data):
    with path.open('x', encoding='utf-8') as output:
        json.dump(data, output, ensure_ascii=False, indent=2)
        output.write('\n')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('baseline', type=Path)
    parser.add_argument('output', type=Path)
    parser.add_argument('--responses', type=Path)
    args = parser.parse_args()
    rows = load_baseline(args.baseline)
    if args.responses is None:
        save(args.output, questions(rows))
    else:
        responses = json.loads(args.responses.read_bytes())
        review, key = pairs(rows, responses, random.SystemRandom())
        args.output.mkdir()
        save(args.output / 'private-key.json', key)
        save(args.output / 'review.json', review)


if __name__ == '__main__':
    main()
