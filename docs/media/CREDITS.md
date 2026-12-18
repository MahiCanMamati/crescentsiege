# README media credits

The six screenshots show Twinlight Vale in the live Crescent Siege package. The world views use the engine viewer with posed travellers and clear weather. Times are local to the zone. The interface shots show the game client connected to a local server. No screenshot has been painted over or composited. The existing banner is concept art.

| File | What it shows | Kind | Engine commit | Assets commit | Capture manifest |
|---|---|---|---|---|---|
| `banner.webp` | Title banner, concept art. Combines the original Crescent Siege crescent-and-water-gauge emblem, Noto Serif lettering and a crop of *The crossing at Siltglass Weir* (concept art). Illustration and composition by Crescent Siege, CC BY 4.0. Generated with OpenAI ImageGen, model family gpt-image, request exec-e4f61b3b-657b-4058-b0bc-b20a1c1fe36c; the complete prompt is request A in the assets repository's CREDITS.md (README gallery section). Copied from assets commit 2002c0388ef1cee1812aa5b5a11af6fd8340bee8. | concept art | — | `2002c0388ef1cee1812aa5b5a11af6fd8340bee8` | — |
| `twinlight-market.jpg` | Pella and Sen at their assigned town positions with a Lunar elf Mage, 16:31. | viewer, 1600 × 900 | `1854ef1fd49a90e1bc76f22a62084c793454daa4` | `6fd1d9305cd75c742083cd67861d5be0805caa7c` | [`captures/twinlight-market.capture.toml`](captures/twinlight-market.capture.toml) |
| `twinlight-crossing.jpg` | A Lunar Warrior and Mage approach the two signs east of Nara, 15:11:40. | viewer, 1600 × 900 | `1854ef1fd49a90e1bc76f22a62084c793454daa4` | `6fd1d9305cd75c742083cd67861d5be0805caa7c` | [`captures/twinlight-crossing.capture.toml`](captures/twinlight-crossing.capture.toml) |
| `twinlight-contract.webp` | Linnet opens Location from Nara’s Shell lesson offer at (293, 219). The full client window shows the destination and directions. | live client, 1600 × 900 | `1854ef1fd49a90e1bc76f22a62084c793454daa4` | `6fd1d9305cd75c742083cd67861d5be0805caa7c` | [`provenance.toml`](provenance.toml) · `twinlight-contract.webp` |
| `twinlight-combat.webp` | Linnet attacks Hushback on the north ridge with Slipthorn in the first hotbar slot. | live client, 1600 × 900 | `1854ef1fd49a90e1bc76f22a62084c793454daa4` | `6fd1d9305cd75c742083cd67861d5be0805caa7c` | [`provenance.toml`](provenance.toml) · `twinlight-combat.webp` |
| `twinlight-shore.jpg` | The western lake seen from the bank, 17:24. | viewer, 1600 × 900 | `1854ef1fd49a90e1bc76f22a62084c793454daa4` | `6fd1d9305cd75c742083cd67861d5be0805caa7c` | [`captures/twinlight-shore.capture.toml`](captures/twinlight-shore.capture.toml) |
| `twinlight-inventory.jpg` | A Solar Warrior inspects the Bell guard set in Twinlight Vale, 13:48. The open inventory sits over the square. | live session, 1024 × 768 | `1854ef1fd49a90e1bc76f22a62084c793454daa4` | `6fd1d9305cd75c742083cd67861d5be0805caa7c` | [`captures/twinlight-inventory`](captures/twinlight-inventory) |

## Reproducing the captures

Use the live `package/` at assets `6fd1d9305cd75c742083cd67861d5be0805caa7c`. All six images use the same checked `crescent.base` package. The viewer, client and server are from engine `1854ef1fd49a90e1bc76f22a62084c793454daa4`. The package was built with `cs-pack` from `1a164615eb8ea86edd30414650daa275440472ce`. Its manifest SHA-256 is `ce89f9faafdedc73767054bf65a5e24b79eee286379f7e8a66de38bb4a221032`.

Use a scratch store. The commands below assume the engine checkout as the working directory and `ASSETS` set to the assets checkout.

```sh
cargo build --locked --release -p cs-pack -p cs-viewer -p cs-server
cargo build --locked --release -p cs-client --features dev
STORE=$(mktemp -d)
target/release/cs-pack build "$ASSETS/package" --out "$STORE" --jobs 1
target/release/cs-pack release --out "$STORE" --realm crescent-dev --channel asset-check --number 1 --created "$(date -u +%FT%TZ)" --package crescent.base@0.1.0
for view in market crossing shore
do
  shot=twinlight-$view
  target/release/cs-viewer "$STORE" --unsigned --channel asset-check --capture "docs/media/captures/$shot.capture.toml" --out "$shot.png"
  magick "$shot.png" -filter Lanczos -resize 1600x -strip -sampling-factor 4:2:0 -quality 90 -interlace Plane "$shot.jpg"
done
```

The three viewer manifests set 3200 × 1800 and 4× multisampling. The inventory uses the session renderer at 1024 × 768. Its capture job starts a local server and presses I after entering town. The placeholder exists only to make the runner save the actual frame. A difference against that blank image is expected.

```sh
JOB=$(mktemp -d)
mkdir "$JOB/session" "$JOB/windows"
cp -R docs/media/captures/twinlight-inventory "$JOB/windows/"
magick -size 1024x768 xc:black "$JOB/windows/twinlight-inventory/image.png"
REPORT=$(mktemp -d)
target/release/cs-client --dev --run-captures "$JOB" --content "$STORE/channels/asset-check.release" --report "$REPORT"
magick "$REPORT/twinlight-inventory/image/actual.png" -strip -sampling-factor 4:2:0 -quality 90 -interlace Plane twinlight-inventory.jpg
```

For the two WebPs, use a local client and server with the same content. Capture the whole 1600 × 900 game window after the arrival title fades. The two local saves stage a Lunar Rogue at the indicated level and location. Assign Slipthorn to slot 1 from the skill journal.

- For the contract, use level 6 with contracts 1 through 5 complete. Talk to Scout Nara at (293, 219), open *Shell lesson* and select Location. The map is the offer’s own screen.
- For combat, use level 10 with contracts 1 through 9 complete. Stand at (256, 101) on Split Crown and orbit the camera until the two fighters are apart in the frame. Select Hushback with Z, attack with R and use 1. Capture the green streak during the strike.

Encode each full frame as RGB WebP with Pillow 13.0.0, quality 91, method 6. The PNG hashes in [the capture record](provenance.toml) identify the chosen frames. Live motion and combat timing vary.
