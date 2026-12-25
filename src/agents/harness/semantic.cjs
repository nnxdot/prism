// Executed by Node under the same access policy as project tests. No emit
// or language service plugins. Keep the result bounded even in monorepos.
const path = require('node:path')
const [file, line, column] = process.argv.slice(1)
const root = process.cwd()
const relative = f => path.relative(root, f)
const inside = f => !relative(f).startsWith('..') && !path.isAbsolute(relative(f))
const ts = require(require.resolve('typescript', { paths: [path.dirname(file)] }))
const config = ts.findConfigFile(path.dirname(file), ts.sys.fileExists)
const opts = { allowJs:true, checkJs:true, noEmit:true, skipLibCheck:true }
let files
if (config && inside(config)) {
  const read = ts.readConfigFile(config, ts.sys.readFile)
  if (read.error) throw Error('Could not parse tsconfig.json')
  const parsed = ts.parseJsonConfigFileContent(read.config, ts.sys, path.dirname(config), { noEmit:true })
  Object.assign(opts, parsed.options)
  files = parsed.fileNames.filter(inside)
} else {
  files = ts.sys.readDirectory(root, ['.ts','.tsx','.js','.jsx','.mts','.cts','.mjs','.cjs'], ['node_modules','dist','build','.git'], ['**/*'])
}
if (!files.includes(file)) files.push(file)
const service = ts.createLanguageService({
  ...ts.sys, getCompilationSettings:()=>opts, getScriptFileNames:()=>files,
  getScriptVersion:()=>'1', getDefaultLibFileName:ts.getDefaultLibFilePath,
  getScriptSnapshot(name) {
    const source = ts.sys.readFile(name)
    return source == null ? undefined : ts.ScriptSnapshot.fromString(source)
  }
})
const program = service.getProgram()
const source = program.getSourceFile(file)
const pos = source.getPositionOfLineAndCharacter(Number(line)-1,Number(column)-1)
const location = (f, offset) => {
  const p = f.getLineAndCharacterOfPosition(offset)
  return relative(f.fileName)+':'+(p.line+1)+':'+(p.character+1)
}
const places = hits => (hits??[]).filter(h=>inside(h.fileName) && program.getSourceFile(h.fileName))
  .slice(0,60).map(h=>location(program.getSourceFile(h.fileName),h.textSpan.start))
const diagnostics = [...service.getSyntacticDiagnostics(file),...service.getSemanticDiagnostics(file)]
console.log(JSON.stringify({
  type:ts.displayPartsToString(service.getQuickInfoAtPosition(file,pos)?.displayParts),
  definitions:places(service.getDefinitionAtPosition(file,pos)),
  references:places(service.getReferencesAtPosition(file,pos)),
  diagnostics:diagnostics.slice(0,20).map(d=>[location(source,d.start??0),d.code,ts.flattenDiagnosticMessageText(d.messageText,' ').slice(0,400)])
}))
