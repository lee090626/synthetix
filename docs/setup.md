# Fresh checkout setup

Synthetix needs Rust; no system Z3 installation is required. On Linux and
macOS the first build downloads Z3's official static release with `curl` and
`unzip` (both must be installed), checks its SHA-256, and keeps only `libz3.a` in `~/.cache/synthetix` (or
`$XDG_CACHE_HOME/synthetix`, or the folder in `AXIOM_Z3_CACHE`). Every
checkout and build folder on the machine shares that one copy, so network is
needed once. On Windows it compiles Z3 from source, which takes a while the
first time.

```bash
git clone <repository-url> synthetix
cd synthetix
rustup show
cargo test --workspace
cargo fmt --all -- --check
cargo build --release -p axiom-cli
./target/release/axiom run examples/rules/fit_price.ax -- 10 20 80
```

Expected result:

```text
result: 20
```

Published CLI archives and the all-platform VSCode extension are attached to
GitHub Releases. The release workflow runs the workspace tests on Linux,
Windows, and macOS before creating the release assets.

A `v*` tag also publishes the CLI to npm (`npm install -g synthetix-cli`, then
`axiom`) and the extension to Open VSX. npm uses trusted
publishing: each of `synthetix-cli` and `synthetix-cli-<platform>` (Windows: `@lee090626/synthetix-cli-win32-x64`) names this
repository and `release.yml` as its trusted publisher on npmjs.com, so no npm
token is stored. The release workflow does not publish to the VSCode
Marketplace: upload the release's `.vsix` at marketplace.visualstudio.com/manage.
Open VSX publishes every tag through its trusted publisher (`synthetix-lang` namespace, this
repository, `release.yml`); its first version needs the `OVSX_PAT` secret. The npm version comes from the tag
(`v0.15.0` → `0.15.0`); the extension version comes from its `package.json`.

To use the VSCode play button, build the CLI first, then package and install
the local extension:

```bash
cd editors/vscode
npx --yes @vscode/vsce package --out /tmp/synthetix-vscode.vsix
node ./check-vsix.js /tmp/synthetix-vscode.vsix
code --install-extension /tmp/synthetix-vscode.vsix --force
```

For the browser workflow, create `synthetix.toml` with an `entry` file and run
`axiom dev`. This starts the local web development server and watches the
imported `.ax` files.

To add rules to an existing JavaScript/TypeScript, Rust, Python or Go app,
run `axiom init` in the app's root folder; it creates `rules/` set up for that
language and prints the import line to use.

Start a new project from the web counter template:

```bash
axiom new my-counter
cd my-counter
axiom check
axiom dev
axiom build
```

The static build writes `dist/app.config.js`. Replace it for staging or
production with browser-visible settings such as `environment` and
`apiBaseUrl`; adapters can read them from `window.synthetix.config`. Do not put
secrets in this file because it is served to every browser.

Open the repository in VSCode, open an `.ax` file, save it once to populate
Problems diagnostics, then click `Run Axiom`.
