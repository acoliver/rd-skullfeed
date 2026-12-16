"""Exercise Android's confirmed Share handoff on a disposable AVD."""
import argparse
from contextlib import closing
from pathlib import Path
import shlex
import sqlite3
import subprocess
import time

import verify_android_visual as visual
import verify_emulator as em


def share(adb, output, name, text, deadline):
    command = shlex.join(['am', 'start', '-W', '-a', 'android.intent.action.SEND',
                          '-t', 'text/plain', '-p', em.PACKAGE_NAME,
                          '--es', 'android.intent.extra.TEXT', text])
    subprocess.run(em.adb_command(adb, 'shell', command), check=True,
                   timeout=em.bounded_timeout(30, deadline))
    tree = em.wait_for_ui(adb, output, name, ['Import Markdown?'], 'confirmation',
                          timeout=30, run_deadline=deadline)
    buttons = [node.get('text') for node in tree.iter()
               if node.get('package') == em.PACKAGE_NAME and node.get('text', '').lower() == 'import']
    if len(buttons) != 1:
        raise ValueError(f'expected one import button: {buttons}')
    em.tap_visible_text(adb, tree, buttons[0], run_deadline=deadline)
    visual.wait_for_ocr_state(adb, output, name + '_deck', ['Field Notes', 'OPEN SUMMARY'],
                              name, timeout=45, run_deadline=deadline)


def verify(adb, output, deadline):
    sample = (Path(__file__).resolve().parents[1] / 'dev-docs/sample-edition.md').read_text()
    edition = sample.replace('Cadillac Desert', 'Field Notes')
    for name, text in [('first', edition), ('duplicate', edition), ('invalid', 'not an edition')]:
        share(adb, output, name, text, deadline)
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
            if rows != [(sample.encode(),), (edition.encode(),)]:
                raise ValueError(f'{name}: unexpected raw revisions ({len(rows)})')
            if conn.execute('SELECT count(*) FROM entries').fetchone() != (6,):
                raise ValueError(f'{name}: unexpected occurrence count')
        print(name, 'passed', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--apk', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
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
        em.launch_app(adb, visual.COMPONENT, run_deadline=deadline)
        visual.wait_for_ocr_state(adb, output, 'initial', visual.DECK_OCR_EXPECTED, 'initial deck',
                                  timeout=60, run_deadline=deadline)
        verify(adb, output, deadline)
    except Exception:
        em.dump_logcat(adb, output, run_deadline=deadline)
        raise
    finally:
        em.kill_emulator(process)


if __name__ == '__main__':
    main()
