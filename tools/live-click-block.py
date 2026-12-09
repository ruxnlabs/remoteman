#!/usr/bin/env python3
"""live-click-block.py gpui|swift OUTPUT — measure 20 clicks with the connected 2232×1198 viewer in front."""
import os
import re
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

viewer, output = sys.argv[1:]
assert viewer in ('swift','gpui')
os.environ['RM_TEST_VIEWER'] = viewer
here = Path(__file__).resolve().parent
check = here.parents[1] / 'live-check'
out = Path(output).resolve()
out.mkdir(parents=True, exist_ok=False)
def run(*args):
    return sp.check_output(args, text=True).strip()
def window():
    return run(check,'window')
def dialog(path, wid):
    sp.run(['screencapture','-x','-o','-l',wid,str(path)],check=True)
    crop = path.with_name('run-crop.png')
    run('sips','-c','290','450','--cropOffset',str(height-300),'0',path,'--out',crop)
    words = run(check,'ocr',crop).splitlines()
    def locate(label):
        for text in words:
            m=re.fullmatch(r'([.\d]+) ([.\d]+) '+label,text,re.I)
            if m:
                return (height-300+290*float(m[2]))/height
    if locate('.*Ausführen') and locate('Abbrechen'):
        return locate('Öffnen:')
def video():
    log=Path.home()/'Library/Logs/remoteman-viewer.log'
    with log.open('rb') as f:
        f.seek(max(0,log.stat().st_size-8192))
        line=f.read().decode(errors='replace').splitlines()[-1]
    if time.time()-log.stat().st_mtime>6 or '2232x1198 HEVC-10-bit 4:4:4' not in line:
        raise RuntimeError('Unexpected stream format or stale viewer log: '+line[:80])
    return line
geometry=window()
m=re.fullmatch(r'(\d+) \(([.\d]+), ([.\d]+), 2232.0, (\d+).0\) front true',geometry)
if not m:
    sys.exit('Expected foreground 2232-wide window: '+geometry)
wid,height=m[1],int(m[4])
with tempfile.TemporaryDirectory() as tmp:
    shot=Path(tmp)/'dialog.png'
    y=dialog(shot,wid)
    if not y:
        run(check,'run-dialog')
        time.sleep(.8)
        y=dialog(shot,wid)
    if not y:
        sys.exit('Run dialog not confirmed')
    try:
        for i in range(20):
            run(check,'key','46')
        run(check,'select-line')
        time.sleep(1.1)
        initial=video()
        # Anchor the identical pixel patch to the bottom of the 1:1 video surface.
        patch_y=height-159
        if abs(round(y*height)-5-patch_y)>3:
            raise RuntimeError('Run dialog moved relative to the calibrated video area')
        (out/'setup.txt').write_text(f'{viewer}\n{geometry}\npatch_y={patch_y} click_y={y}\n{initial}\n')
        sp.run([sys.executable,str(here/'measure-live-click.py'),str(out),'--trials','20','--height',str(height),
                '--patch-y',str(patch_y),'--click-y',str(y)],check=True)
        with (out/'setup.txt').open('a') as f:
            print(video(),file=f)
        summary=run(sys.executable,here/'read-live-click.py',out)
        print(summary,flush=True)
        (out/'summary.txt').write_text(summary+'\n')
    finally:
        if window()==geometry and dialog(shot,wid):
            run(check,'key','53')
