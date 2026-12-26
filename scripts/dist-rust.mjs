// Packs the built Rust Gabay into the same installer the Electron version used (same app id, so it updates in place).
// Run after: vite build, and cargo build --release -p app -p native. Usage: node scripts/dist-rust.mjs [cargo target folder]
import { execFileSync } from 'node:child_process'
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'

const release = join(process.argv[2] ?? process.env.CARGO_TARGET_DIR ?? 'rust/target', 'release')
const app = 'dist/app'
const { version } = JSON.parse(readFileSync('package.json', 'utf8'))
const cargo = /\[workspace\.package\]\s*version = "([^"]+)"/.exec(readFileSync('rust/Cargo.toml', 'utf8'))?.[1]
const tauri = JSON.parse(readFileSync('rust/app/tauri.conf.json', 'utf8')).version
if (version !== cargo || version !== tauri) throw new Error(`versions differ: package.json ${version}, Cargo.toml ${cargo}, tauri.conf.json ${tauri}`)

rmSync(app, { recursive: true, force: true })
mkdirSync(app, { recursive: true })
for (const f of ['Gabay.exe', 'gabay-native.exe']) copyFileSync(join(release, f), join(app, f))
// Only some toolchains link WebView2's loader as a separate file.
if (existsSync(join(release, 'WebView2Loader.dll'))) copyFileSync(join(release, 'WebView2Loader.dll'), join(app, 'WebView2Loader.dll'))
copyFileSync('LICENSE', join(app, 'LICENSE.txt'))
writeFileSync(join(app, 'THIRD-PARTY-NOTICES.txt'), notices())

const cli = 'node_modules/electron-builder/cli.js'
execFileSync(process.execPath, [cli, '--win', '--publish', 'never', '--prepackaged', app], { stdio: 'inherit' })

/** The page's notices, then the license text of every crate in the Windows build; the same text is written once. */
function notices() {
  const meta = JSON.parse(
    execFileSync('cargo', ['metadata', '--format-version', '1', '--locked', '--filter-platform', 'x86_64-pc-windows-msvc'], { cwd: 'rust', maxBuffer: 1 << 28 })
  )
  const nodes = new Map(meta.resolve.nodes.map((n) => [n.id, n]))
  const used = new Set()
  const visit = (id) => {
    if (used.has(id)) return
    used.add(id)
    for (const d of nodes.get(id).deps) if (d.dep_kinds.some((k) => k.kind === null)) visit(d.pkg)
  }
  meta.workspace_members.forEach(visit)
  const texts = new Map()
  for (const p of meta.packages.filter((p) => used.has(p.id) && p.source).sort((a, b) => a.name.localeCompare(b.name))) {
    const dir = dirname(p.manifest_path)
    const files = readdirSync(dir).filter((f) => /^(licen[cs]e|copying|notice|unlicense)/i.test(f) && !/\.(rs|toml|html)$/i.test(f))
    const text = files.map((f) => { try { return readFileSync(join(dir, f), 'utf8').replace(/\r\n/g, '\n').trim() } catch { return '' } }).filter(Boolean).join('\n\n')
    const key = text || `License: ${p.license ?? 'see ' + p.repository} (${p.repository ?? 'no address given'})`
    texts.set(key, [...(texts.get(key) ?? []), `${p.name} ${p.version}`])
  }
  const line = '='.repeat(78)
  const page = readFileSync('resources/THIRD-PARTY-NOTICES.txt', 'utf8').replace(/^Electron and Chromium ship.*\r?\n/m, '')
  return page.trimEnd() + '\n\n' + [...texts].map(([t, who]) => `${line}\n${who.join(', ')}\n${line}\n${t}\n`).join('\n')
}
