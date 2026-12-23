# Contributing

## Reporting a broken source

Open an issue with the plugin name and version, what fails (home, search, details, chapters, or pages), and an example title or URL.

## Changing a plugin

1. Fork the repository and branch from `main`.
2. Make the change under `plugins/<name>/`.
3. Increase `version` in `manifest.json` so Ito offers existing users an update. Bump the crate version in `Cargo.toml` as well.
4. If the change needs a newer Ito, raise `min_app_version` in the same commit as the code change. The build keeps the previous version and offers it to people on an older Ito automatically. If the site changed so that older versions no longer work, set `oldest_working_version` (for example `"2.4.4"`) in `manifest.json`; versions older than it are never offered.
5. Run `ito-pkg pack --expect-abi 3` in the plugin directory, then `ito-pkg verify <name>.ito --expect-abi 3`.
6. From the repository root, follow step 6 of [Adding a plugin](#adding-a-plugin) to install the package from a local repository and test the changed behavior.
7. Open a pull request describing what broke, what changed, and how you tested it.

Keep each pull request to one plugin where possible.

## Adding a plugin

New to Ito plugins? Start with the [plugin author quickstart](https://atiinlabs.github.io/ito-rs/). Run the commands below from your fork’s repository root.

1. Install the tools:

   ```sh
   rustup target add wasm32-unknown-unknown
   cargo install --locked --git https://github.com/AtiinLabs/ito-pkg \
     --rev e481cd40931ff1563ee7159753373a6125acf2ac
   ```

2. Pick a plugin name and media kind (`manga`, `anime`, or `novel`), then scaffold it:

   ```sh
   name=my-source
   kind=manga
   (cd plugins && ito-pkg new "$name" --type "$kind")
   ```

   This creates `Cargo.toml` pinned to ito-rs 0.11.0 (ABI 3), a `Cargo.lock` to commit, a `manifest.json` targeting Ito 1.7.0 or newer, and a starter `src/lib.rs`. Use the packer from step 1 rather than an older installed copy.

3. Edit `manifest.json`:
   - `id`: `com.<author>.<name>`. Do not keep `com.example`.
   - `name`, `url` (the site), `author`, `description`, `language`, `languages`.
   - `sourceUrl`: `https://github.com/ito-community/sources`.
   - `contentRating` and `nsfw` to match the site.
   - `version`: start at `1.0.0`.

4. Add `icon.png` to the plugin directory.

5. Implement the provider, then package and check it:

   ```sh
   ito-pkg pack --path "plugins/$name" --expect-abi 3
   ito-pkg verify "plugins/$name/$name.ito" --expect-abi 3
   ```

6. Test it in Ito from a local repository. Set `name` to the plugin directory name if you skipped step 2. Use `http://localhost:8080` in Simulator, or replace `localhost` with your computer’s LAN address for a physical device.

   ```sh
   preview=$(mktemp -d)
   url=http://localhost:8080
   mkdir -p "$preview/packages"
   cp "plugins/$name/$name.ito" "$preview/packages/"
   ito-pkg repo --input "$preview/packages" --output "$preview/public" --url "$url"
   ito-pkg serve --path "$preview/public" --port 8080
   ```

   In Ito, go to **Browse → Repositories → Add Repository** and enter the same URL. Install the plugin and check its home, a listing, search, details, and reading a chapter or playing an episode.

7. Open a pull request.

## Guidelines

- Do not commit build output (`target/`, `*.ito`).
- Do not commit credentials, tokens, or cookies.
- Send only the headers a site requires, such as `Referer` for image CDNs.
