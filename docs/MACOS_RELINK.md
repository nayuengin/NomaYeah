# macOSでlibmp3lameを差し替えて再リンクする

各 GitHub Release には、Windows 用 NSIS インストーラーおよび macOS (Apple Silicon / `aarch64-apple-darwin`) 用アプリバンドルアーカイブ（`NomaYeah_<version>_macos-arm64.zip`）と同時に、共通の再リンクキット `vX.Y.Z-lgpl-relink-kit.zip` が添付されます。キットは、同じ release tag の完全なアプリケーションソース、`mp3lame-encoder-0.2.5`、`mp3lame-sys-0.1.11`、その crate に同梱された LAME 3.100 ソース（コンパイル対象の `libmp3lame` は `LGPL-2.0-or-later` と `gain_analysis.c`/`.h` の `LGPL-2.1-or-later` が混在）、ライセンス本文（`GNU-LGPL-2.0.txt` / `GNU-LGPL-2.1.txt` / `GNU-LGPL-3.0.txt` / `GNU-GPL-3.0.txt`）、notice、SHA-256 manifest を含みます。

Windows 向けの手順は [`docs/WINDOWS_RELINK.md`](WINDOWS_RELINK.md) を参照してください。

## 必要環境

- macOS 12 以降（Apple Silicon / `aarch64-apple-darwin`）
- Xcode Command Line Tools（`xcode-select --install` で `clang` / `make` / `codesign` / `sips` / `iconutil` を導入済みであること）
- Rust stable（`aarch64-apple-darwin`、MSRV 1.95 以上。`xtask` は 1.88 以上）

## 1. キットを検証する

### 方法A: macOS 標準の `shasum` で展開済みファイルを検証する

ZIP を展開したディレクトリへ移動し、`SHA256SUMS.txt` 記載の全ファイルを検証します。POSIX 実行ビットを保持して展開するため、ターミナルから `ditto -x -k` または `unzip` で展開してください。

```bash
mkdir -p relink-kit
ditto -x -k ./vX.Y.Z-lgpl-relink-kit.zip ./relink-kit
cd relink-kit
shasum -a 256 -c SHA256SUMS.txt
```

### 方法B: `cargo xtask` で ZIP アーカイブを直接検証する

リポジトリ（または展開後の `relink-workspace/`）から、アーカイブ構造・エントリ属性・重複有無・全ファイルの SHA-256 を一括検証できます。

```bash
cargo xtask relink-kit --verify ./vX.Y.Z-lgpl-relink-kit.zip
```

## 2. LAME を変更する

`third-party-source/mp3lame-sys-0.1.11/lame-3.100/` を編集するか、互換性を確認した差し替えソースで置換します。crate の Rust FFI を変更する場合は `third-party-source/mp3lame-sys-0.1.11/src/`、safe wrapper を変更する場合は `third-party-source/mp3lame-encoder-0.2.5/src/` を編集します。

> **注意**: GUI の展開ツールなどで展開し、`lame-3.100/configure` 等のシェルスクリプトから POSIX 実行権限が落ちた場合は、ビルド前に次を実行して実行権限を復元してください。
>
> ```bash
> chmod +x third-party-source/mp3lame-sys-0.1.11/lame-3.100/configure \
>          third-party-source/mp3lame-sys-0.1.11/lame-3.100/config.sub \
>          third-party-source/mp3lame-sys-0.1.11/lame-3.100/config.guess \
>          third-party-source/mp3lame-sys-0.1.11/lame-3.100/install-sh \
>          third-party-source/mp3lame-sys-0.1.11/lame-3.100/missing \
>          third-party-source/mp3lame-sys-0.1.11/lame-3.100/depcomp
> ```

## 3. ローカルソースへ差し替えて再リンクする

`application-source/` は release tag の完全かつ未変更のソースです。`relink-workspace/` はそのコピーにキット内の 2 crate を選ぶ Cargo の `patch` だけを追加し、対応する lockfile を生成した作業用ツリーです。

必ず `relink-workspace/` へ移動してからビルドを実行してください。

```bash
(
  cd relink-workspace
  cargo build --release --locked
)
```

`mp3lame-sys` の Unix 向けビルドスクリプト（`autotools`）が LAME の C ソースを Apple Clang / `make` で静的ライブラリへコンパイルし、Rust アプリケーションを再リンクします。環境変数 `CARGO_TARGET_DIR` を設定していない場合、生成物は `relink-workspace/target/release/nomayeah`（GUI）および `relink-workspace/target/release/nomayeah-mcp`（MCP サーバー）に出力されます。

### `.app` バンドルの再構築・再署名（任意）

再リンクしたバイナリを `NomaYeah.app` としてパッケージングし直す場合は、次のいずれかを行います。

- **方法 1（推奨）**: `relink-workspace/` 内で `cargo xtask bundle-macos` を実行する（`[profile.dist]`＋パスリマップ・個人パス自動監査・`AppIcon.icns` 生成・ad-hoc 署名まで自動で完了し、`relink-workspace/target/dist/macos/NomaYeah_<version>_macos-arm64.zip` が出力されます）。
- **方法 2（既存 `.app` のバイナリ差し替え）**: 展開済みの `NomaYeah.app/Contents/MacOS/nomayeah` と `NomaYeah.app/Contents/MacOS/nomayeah-mcp` を上記ビルド成果物で置き換え、ad-hoc 署名をやり直します。

```bash
cp relink-workspace/target/release/nomayeah     /Applications/NomaYeah.app/Contents/MacOS/nomayeah
cp relink-workspace/target/release/nomayeah-mcp /Applications/NomaYeah.app/Contents/MacOS/nomayeah-mcp
chmod 755 /Applications/NomaYeah.app/Contents/MacOS/nomayeah \
          /Applications/NomaYeah.app/Contents/MacOS/nomayeah-mcp
codesign --force --sign - --identifier io.github.nayuengin.nomayeah.mcp \
  /Applications/NomaYeah.app/Contents/MacOS/nomayeah-mcp
codesign --force --sign - /Applications/NomaYeah.app
codesign --verify --deep --strict --verbose=2 /Applications/NomaYeah.app
```

## 4. MP3 回帰を確認する

```bash
(
  cd relink-workspace
  cargo test --release --locked
)
```

特に、MP3 frame sync、CBR/VBR、48 kHz を超える入力の sample-rate 変換、ID3 metadata の golden tests が成功することを確認してください。
