"""Optional Jedi backend. Never load or execute the target as a script."""
import json
import sys
from pathlib import Path
import jedi

file, line, column = sys.argv[1:]
root = Path.cwd()
project = jedi.Project(path=root, load_unsafe_extensions=False)
script = jedi.Script(path=file, project=project)
pos = int(line), int(column)-1

def places(items):
    return [f"{p.module_path.relative_to(root)}:{p.line}:{p.column+1}"
            for p in items if p.module_path and root in p.module_path.parents and p.column is not None][:60]

print(json.dumps(dict(
    definitions=places(script.goto(*pos, follow_imports=True)),
    references=places(script.get_references(*pos, scope="project")),
    types=[p.description for p in script.infer(*pos)][:10],
    syntax=[(p.line,p.column+1,p.get_message()) for p in script.get_syntax_errors()][:20],
)))
