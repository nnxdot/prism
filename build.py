"""Convenience wrapper. Only the optional source comparison reads a sibling tree."""
import argparse
import filecmp
import os
from pathlib import Path
import shutil
import subprocess

ROOT = Path(__file__).resolve().parent


def shared(root):
    base = root / 'agents/harness'
    if not base.is_dir():
        raise SystemExit(f'Missing {base}')
    paths = [root / 'tools/prism.rs']
    paths.extend(p for p in base.rglob('*') if p.is_file() and '__pycache__' not in p.parts)
    return {p.relative_to(root): p for p in paths}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['build', 'test', 'verify'])
    parser.add_argument('--host', type=Path, help='optional Community checkout for integration comparisons')
    parser.add_argument('--release', action='store_true')
    args = parser.parse_args()
    if args.host:
        ours = shared(ROOT / 'src')
        theirs = shared(args.host / 'crates/lumen-engine/src')
        if ours.keys() != theirs.keys() or any(not filecmp.cmp(src, theirs[k], shallow=False) for k, src in ours.items()):
            raise SystemExit('Prism integration sources differ')
        print('Embedded Prism sources match.')
    action = 'check' if args.action == 'verify' else args.action
    cmd = ['cargo', action, '--locked']
    if args.release:
        cmd.append('--release')
    env = dict(os.environ)
    target = Path(env.get('CARGO_TARGET_DIR', ROOT/'target')).resolve()
    env['CARGO_TARGET_DIR'] = str(target)
    subprocess.run(cmd, cwd=ROOT, env=env, check=True)
    if action == 'build':
        binary = 'prism.exe' if os.name == 'nt' else 'prism'
        (ROOT/'dist').mkdir(exist_ok=True)
        shutil.copy2(target/('release' if args.release else 'debug')/binary, ROOT/'dist'/binary)


if __name__ == '__main__':
    main()
