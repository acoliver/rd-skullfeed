"""Exercise Android's confirmed Share handoff on a disposable AVD."""
import argparse
from contextlib import closing
from pathlib import Path
import re
import shlex
import sqlite3
import subprocess
import time
import traceback

import verify_android_visual as visual
import verify_emulator as em


def provider_document(adb, text, deadline):
    def content(*args, data=None):
        return subprocess.check_output(em.adb_command(adb, 'shell', shlex.join(['content', *args])),
                                       input=data, timeout=em.bounded_timeout(20, deadline))

    collection = 'content://media/external/downloads'
    name = f'skullfeed-{time.monotonic_ns()}.md'
    content('insert', '--uri', collection, '--bind', f'_display_name:s:{name}',
            '--bind', 'mime_type:s:text/markdown')
    result = content('query', '--uri', collection, '--projection', '_id',
                     '--where', f"_display_name='{name}'")
    rows = re.findall(rb'_id=(\d+)', result)
    if len(rows) != 1:
        raise ValueError(f'could not locate the disposable MediaStore fixture: {result!r}')
    uri = collection + '/' + rows[0].decode()
    content('write', '--uri', uri, data=text.encode())
    if content('read', '--uri', uri) != text.encode():
        raise ValueError('MediaStore fixture did not round-trip')
    return uri


def _write_am_start_log(output, name, command, *, stdout='', stderr='', status=''):
    def text(value):
        if isinstance(value, bytes):
            return value.decode(errors='replace')
        return value or ''

    sections = [f'command: {shlex.join(command)}', f'status: {status}']
    if stdout:
        sections.extend(['stdout:', text(stdout)])
    if stderr:
        sections.extend(['stderr:', text(stderr)])
    (output / f'{name}_am_start.log').write_text('\n'.join(sections) + '\n')


def _start_intent(adb, output, name, command, deadline):
    adb_command = em.adb_command(adb, 'shell', command)
    timeout = em.bounded_timeout(30, deadline)
    try:
        result = subprocess.run(adb_command, capture_output=True, text=True,
                                timeout=timeout, check=False)
    except subprocess.TimeoutExpired as error:
        _write_am_start_log(output, name, adb_command, stdout=error.stdout,
                            stderr=error.stderr, status=f'timed out after {timeout:g}s')
        raise ValueError(f'{name}: am start timeout after {timeout:g}s') from error

    _write_am_start_log(output, name, adb_command, stdout=result.stdout,
                        stderr=result.stderr, status=f'exit {result.returncode}')
    response = f'{result.stdout or ""}\n{result.stderr or ""}'
    if re.search(r'^\s*Status:\s*timeout\b', response, flags=re.IGNORECASE | re.MULTILINE):
        raise ValueError(f'{name}: am start reported timeout: {response.strip()}')
    if result.returncode != 0:
        raise ValueError(f'{name}: am start failed with exit {result.returncode}: {response.strip()}')


def share(adb, output, name, text, deadline, uri):
    if name == 'open':
        command = shlex.join(['am', 'start', '-W', '-a', 'android.intent.action.VIEW',
                              '-d', uri, '-t', 'text/markdown', '--grant-read-uri-permission',
                              '-p', em.PACKAGE_NAME])
    else:
        command = shlex.join(['am', 'start', '-W', '-a', 'android.intent.action.SEND',
                              '-t', 'text/plain', '-p', em.PACKAGE_NAME,
                              '--es', 'android.intent.extra.TEXT', text])
    _start_intent(adb, output, name, command, deadline)
    tree = em.wait_for_ui(adb, output, name, ['Import Markdown?'], 'confirmation',
                          timeout=30, run_deadline=deadline)
    buttons = [node.get('text') for node in tree.iter()
               if node.get('package') == em.PACKAGE_NAME and node.get('text', '').lower() == 'import']
    if len(buttons) != 1:
        raise ValueError(f'expected one import button: {buttons}')
    em.tap_visible_text(adb, tree, buttons[0], run_deadline=deadline)
    visual.wait_for_ocr_state(adb, output, name + '_deck',
                              ['Open Notes' if name == 'open' else 'Field Notes', 'OPEN SUMMARY'],
                              name, timeout=45, run_deadline=deadline)


def verify_import_state(adb, output, deadline, name, expected):
    end = min(deadline, time.monotonic() + 15)
    while True:
        listing = subprocess.check_output(em.adb_command(adb, 'shell', 'run-as', em.PACKAGE_NAME,
            'find', 'files/inbox', '-type', 'f'), text=True, timeout=em.bounded_timeout(10, deadline))
        files = listing.splitlines()
        if (not files if name != 'invalid' else len(files) == 1 and '/quarantine/' in files[0]):
            break
        if time.monotonic() >= end:
            raise ValueError(f'unprocessed {name}: {files}')
        time.sleep(0.25)
    db = visual.capture_database(adb, output, run_deadline=deadline, name=name + '.sqlite3')
    with closing(sqlite3.connect(db)) as conn:
        rows = conn.execute('SELECT raw FROM edition_revisions ORDER BY import_order').fetchall()
        if rows != expected:
            raise ValueError(f'{name}: unexpected raw revisions ({len(rows)})')
        if conn.execute('SELECT count(*) FROM entries').fetchone() != (6,):
            raise ValueError(f'{name}: unexpected occurrence count')
    print(name, 'passed', flush=True)


def verify_immediate(adb, output, deadline):
    sample = (Path(__file__).resolve().parents[1] / 'dev-docs/sample-edition.md').read_text()
    edition = sample.replace('Cadillac Desert', 'Field Notes')
    expected = [(sample.encode(),), (edition.encode(),)]

    em.launch_app(adb, visual.COMPONENT, run_deadline=deadline)
    visual.wait_for_ocr_state(adb, output, 'immediate_initial_deck', visual.DECK_OCR_EXPECTED,
                              'initial native deck', timeout=em.STARTUP_TIMEOUT,
                              run_deadline=deadline)
    for name, text in [('first', edition), ('duplicate', edition),
                       ('invalid', 'not an edition')]:
        share(adb, output, name, text, deadline, None)
        verify_import_state(adb, output, deadline, name, expected)


def verify(adb, output, deadline, *, immediate_share=False):
    if immediate_share:
        verify_immediate(adb, output, deadline)
        return

    sample = (Path(__file__).resolve().parents[1] / 'dev-docs/sample-edition.md').read_text()
    edition = sample.replace('Cadillac Desert', 'Field Notes')
    opened = edition.replace('Field Notes', 'Open Notes')
    uri = provider_document(adb, opened, deadline)
    expected = [(sample.encode(),), (opened.encode(),)]
    for name, text in [('open', opened), ('first', edition), ('duplicate', edition), ('invalid', 'not an edition')]:
        if name == 'first':
            expected.append((edition.encode(),))
        share(adb, output, name, text, deadline, uri)
        verify_import_state(adb, output, deadline, name, expected)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--apk', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--immediate-share', action='store_true',
                        help='launch the native reader before its first text-share import')
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True)
    adb = em.find_adb()
    apk = em.validate_apk(args.apk)
    deadline = time.monotonic() + em.RUN_TIMEOUT
    process = em.boot_emulator(adb)
    try:
        em.wait_for_boot(adb, process=process, run_deadline=deadline)
        em._ensure_emulator_alive(process)
        em.set_screen_size(adb, run_deadline=deadline)
        em.install_apk(adb, apk, run_deadline=deadline)
        em._ensure_emulator_alive(process)
        verify(adb, output, deadline, immediate_share=args.immediate_share)
    except Exception:
        (output / 'failure.txt').write_text(traceback.format_exc())
        try:
            em.dump_logcat(adb, output, run_deadline=time.monotonic() + 5)
        except Exception as log_error:
            (output / 'logcat_error.txt').write_text(f'{type(log_error).__name__}: {log_error}\n')
        raise
    finally:
        em.kill_emulator(process)


if __name__ == '__main__':
    main()
