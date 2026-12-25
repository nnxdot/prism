"""End-to-end tests. Bind a local stand-in before invoking any model."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

BIN = Path(__file__).resolve().parents[1]/'dist'/('prism.exe' if os.name == 'nt' else 'prism')


class StandIn(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.calls.append((self.path, data))
        message = {'role':'assistant', 'content':'finished'}
        if len(self.server.calls) == 1:
            name, args = self.server.action
            message = {'role':'assistant', 'content':None, 'tool_calls':[{
                'id':'call1', 'type':'function',
                'function':{'name':name, 'arguments':json.dumps(args)}
            }]}
        result = {'choices':[{'index':0,'message':message,
                  'finish_reason':'tool_calls' if 'tool_calls' in message else 'stop'}]}
        payload = json.dumps(result).encode()
        self.send_response(200)
        self.send_header('Content-Type','application/json')
        self.send_header('Content-Length',str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


class PrismCLI(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.project = Path(temp.name)

    def invoke(self, *args):
        env = {key:os.environ[key] for key in ('PATH','SystemRoot','TEMP','TMP','TMPDIR') if key in os.environ}
        return subprocess.run([str(BIN),*args], input='Inspect sample.txt', capture_output=True,
                              text=True, timeout=20, cwd=self.project, env=env)

    def run_action(self, name, args, edit=False):
        # An occupied port is a setup failure. Never fall back to a live model.
        with HTTPServer(('127.0.0.1',11434), StandIn) as server:
            server.action = (name,args)
            server.calls = []
            thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
            thread.start()
            try:
                result = self.invoke('--model','ollama/mock','--project','.',*(['--edit'] if edit else []),'-')
            finally:
                server.shutdown()
                thread.join()
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn('finished',result.stdout)
        self.assertGreaterEqual(len(server.calls),2)
        for path,request in server.calls:
            self.assertEqual(path,'/v1/chat/completions')
            self.assertEqual(request['model'],'mock')
        names = {tool['function']['name'] for tool in server.calls[0][1]['tools']}
        self.assertFalse(names.intersection({'Bash','Verify','Semantic','CallMCP','CallTool'}))
        self.assertEqual('Write' in names,edit)
        return json.dumps(server.calls[1][1]['messages'])

    def test_read_only(self):
        (self.project/'sample.txt').write_text('fixture#127')
        reply = self.run_action('Read',{'file_path':'sample.txt'})
        self.assertIn('fixture#127',reply)

    def test_refuse_write(self):
        self.run_action('Write',{'file_path':'unexpected.txt','content':'unexpected'})
        self.assertFalse((self.project/'unexpected.txt').exists())

    def test_edit(self):
        self.run_action('Write',{'file_path':'sample.txt','content':'new text'},edit=True)
        self.assertEqual((self.project/'sample.txt').read_text(),'new text')

    def test_protected_path(self):
        (self.project/'.env').write_text('private-marker-123')
        self.assertNotIn('private-marker-123',self.run_action('Read',{'file_path':'.env'}))

    def test_edit_existing(self):
        f = self.project/'sample.txt'
        f.write_bytes(b'old text\r\n')
        self.run_action('Edit',{'file_path':'sample.txt','old_string':'old','new_string':'new'},edit=True)
        self.assertEqual(f.read_bytes(), b'new text\r\n')

    def test_no_shell_even_in_edit_mode(self):
        result = self.run_action('Bash',{'command':'echo unexpected'},edit=True)
        self.assertIn('Tool unavailable',result)

    def test_parent_is_out_of_scope(self):
        with tempfile.TemporaryDirectory(dir=self.project.parent) as sibling:
            other = Path(sibling)/'outside.txt'
            other.write_text('outside-marker')
            args = {'file_path':'../'+other.parent.name+'/outside.txt'}
            self.assertNotIn('outside-marker', self.run_action('Read',args))

    def test_cli_options(self):
        self.assertIn('ollama',self.invoke('--providers').stdout)
        self.assertIn('Read-only',self.invoke('--help').stdout)
        for args in [('--model','ollama/mock','hello'), ('--project','.','hello'),
                     ('--model','unknown/mock','--project','.','hello'),
                     ('--model','go/mock','--project','.','hello')]:
            self.assertNotEqual(self.invoke(*args).returncode,0)


if __name__ == '__main__':
    unittest.main()
