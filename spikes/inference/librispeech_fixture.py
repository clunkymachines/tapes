"""Build the M0 benchmark from public LibriSpeech dev-clean clips (CC BY 4.0)."""

import array
import json
from pathlib import Path
import subprocess
import urllib.parse
import urllib.request
import wave

rate = 16_000
root = Path('.m0/fixtures/librispeech')
root.mkdir(parents=True, exist_ok=True)

source_ids = {
    0: ('2277-149896-0000', '2277-149896-0001', '2277-149896-0002'),
    100: ('2035-147960-0005', '2035-147960-0006', '2035-147960-0007'),
    200: ('2086-149220-0023', '2086-149220-0024', '2086-149220-0025'),
}


def group(offset):
    query = urllib.parse.urlencode(dict(dataset='openslr/librispeech_asr', config='clean', split='validation', offset=offset, length=3))
    with urllib.request.urlopen(f'https://datasets-server.huggingface.co/rows?{query}', timeout=20) as response:
        rows = [entry['row'] for entry in json.load(response)['rows']]
    if tuple(row['id'] for row in rows) != source_ids[offset]:
        raise ValueError(f'LibriSpeech row order changed at offset {offset}')
    return rows

clips = []
for rows in zip(*(group(offset) for offset in source_ids)):
    for row in rows:
        source = root / (row['id'] + '.audio')
        if not source.exists():
            with urllib.request.urlopen(row['audio'][0]['src'], timeout=25) as response:
                source.write_bytes(response.read())
        pcm = subprocess.check_output(['ffmpeg', '-loglevel', 'error', '-nostdin', '-i', str(source), '-ac', '1', '-ar', str(rate), '-f', 's16le', '-'])
        clips.append((row, array.array('h', pcm)))

for overlap in (False, True):
    timeline = array.array('h')
    regions = []
    for index, (row, samples) in enumerate(clips):
        if len(timeline) / rate > 105:
            break
        join = rate // 2 if overlap and index in (2, 5) else 0
        if timeline and not join:
            timeline.extend(array.array('h', [0]) * rate)
        start = len(timeline) - join
        for i in range(join):
            timeline[start + i] = (timeline[start + i] + samples[i]) // 2
        timeline.extend(samples[join:])
        regions.append(dict(id=row['id'], speaker_id=row['speaker_id'], text=row['text'], start_sample=start, end_sample=len(timeline)))
    name = 'overlap' if overlap else 'turns'
    (root / f'{name}.json').write_text(json.dumps(regions, indent=2) + '\n')
    with wave.open(str(root / f'{name}.wav'), 'wb') as wav:
        wav.setparams((1, 2, rate, 0, 'NONE', 'uncompressed'))
        wav.writeframes(timeline.tobytes())
    print(name, len(timeline) / rate, [region['id'] for region in regions])
