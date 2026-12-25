"""Build the Prism CLI against a pinned, disposable Lumen engine source tree."""
import argparse
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parent
BUILD = ROOT / '.build'
PIN = json.loads((ROOT / 'host.json').read_text())
REV = PIN['revision']
MODULES = [Path('agents/harness'), Path('tools/prism.rs')]


def git(source, *args):
    return subprocess.check_output(['git', '-C', str(source), *args])


def sources(local):
    if local is not None:
        source = local.resolve()
    else:
        source = BUILD / 'host.git'
        if not source.exists():
            subprocess.run(['git', 'init', '--bare', str(source)], check=True)
        if subprocess.run(['git', '-C', str(source), 'cat-file', '-e', REV], stderr=subprocess.DEVNULL).returncode:
            git(source, 'fetch', '--no-tags', '--depth=1', PIN['repository'], REV)
    if git(source, 'rev-parse', '--verify', REV+'^{commit}').decode().strip() != REV:
        raise SystemExit('Engine revision mismatch')
    return source


def stage(source, standalone):
    # Never compile the working copy of the host. Never update the user's checkout.
    host = BUILD / ('cli' if standalone else 'embedded')
    with tempfile.TemporaryDirectory(dir=BUILD) as tmp:
        fresh = Path(tmp)
        with tarfile.open(fileobj=io.BytesIO(git(source, 'archive', '--format=tar', REV))) as archive:
            for member in archive:
                if member.isdir():
                    continue
                path = fresh/member.name
                if not member.isfile() or not path.resolve().is_relative_to(fresh):
                    raise ValueError('Unexpected archive path')
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(archive.extractfile(member).read())
        engine = fresh/'crates/lumen-engine/src'
        for rel in MODULES:
            target = engine/rel
            original = ROOT/'src'/rel
            if original.is_dir():
                shutil.rmtree(target)
                shutil.copytree(original, target, ignore=shutil.ignore_patterns('__pycache__', '.*'))
            else:
                shutil.copyfile(original, target)
        if standalone:
            harness = engine/'agents/harness'
            shutil.copyfile(ROOT/'src/cli.rs', harness/'cli.rs')
            shutil.copyfile(ROOT/'src/main.rs', engine/'bin/prism.rs')
            mod = harness/'mod.rs'
            code = mod.read_text()
            marker = 'let round = stats.rounds;'
            if code.count(marker) != 1:
                raise ValueError('Review CLI round limit against the new harness')
            code = code.replace(marker, marker+'\n        if round >= 12 { return Err("Prism CLI request limit reached.".into()); }')
            code = code.replace('You are Prism in Lumen.', 'You are Prism in the terminal.')
            mod.write_text(code+'\npub mod cli;\n')
        if host.exists():
            shutil.rmtree(host)
        fresh.rename(host)
    return host


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['build', 'test', 'verify'])
    parser.add_argument('--host', type=Path, help='local lumen-community Git repository with the pinned commit')
    parser.add_argument('--release', action='store_true')
    args = parser.parse_args()
    BUILD.mkdir(exist_ok=True)
    source = sources(args.host)
    if args.action == 'verify':
        for rel in MODULES:
            root = ROOT/'src'/rel
            files = [p for p in root.rglob('*') if p.is_file()] if root.is_dir() else [root]
            prefix = 'crates/lumen-engine/src/'
            expected = git(source,'ls-tree','-r','--name-only',REV,'--',prefix+rel.as_posix()).decode().splitlines()
            actual = {prefix+p.relative_to(ROOT/'src').as_posix():p for p in files}
            if set(expected) != set(actual) or any(git(source,'show',REV+':'+k)!=p.read_bytes() for k,p in actual.items()):
                raise SystemExit(f'{rel} differs from the pinned Lumen copy')
        print('Prism sources match the pinned Lumen integration.')
        return
    host = stage(source, True)
    env = dict(os.environ)
    env['CARGO_TARGET_DIR'] = str(Path(env.get('CARGO_TARGET_DIR', ROOT/'target')).resolve())
    cargo = ['cargo', args.action, '--locked', '-p', 'lumen-engine']
    if args.release:
        cargo.append('--release')
    if args.action == 'test':
        cargo.extend(['--lib', 'agents::harness::'])
    else:
        cargo.extend(['--bin', 'prism'])
    subprocess.run(cargo, check=True, cwd=host, env=env)
    if args.action == 'build':
        binary = 'prism.exe' if os.name == 'nt' else 'prism'
        path = Path(env['CARGO_TARGET_DIR'])/('release' if args.release else 'debug')/binary
        (ROOT/'dist').mkdir(exist_ok=True)
        shutil.copy2(path, ROOT/'dist'/binary)
        print('Built', ROOT/'dist'/binary)


if __name__ == '__main__':
    main()
