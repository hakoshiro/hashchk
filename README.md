# hashchk

ファイルのハッシュ値を計算し、配布元の値や保存した一覧と照合するソフトです。
CUI（`hashchk`）とGUI（`hashchk-gui`）があり、同じ処理本体を使います。

## 使い方

```
hashchk sum フォルダ名 --save               フォルダ名/hashchk.txt に一覧を保存する
hashchk sum フォルダ名1 フォルダ名2 --save  それぞれのフォルダに一覧を保存する
hashchk check フォルダ名                    一覧と実際のファイルを照合する
hashchk update フォルダ名                   新しいファイルを追加し、消えたファイルを記録する
hashchk prune フォルダ名                    削除済みの記録を消す
hashchk verify ファイル名 期待値            1つのファイルを、期待値と照合する
hashchk sum ファイル名 --time               計算し、かかった時間と速度も表示する
hashchk info                                このCPUで使う命令を表示する
hashchk help                                すべてのオプションと終了コードを表示する
```

GUIでは、ファイルやフォルダを画面にドラッグ＆ドロップするか、ボタンで追加します。
実行ファイルにフォルダを引数で渡すと、追加した状態で開きます。

GUIで選択した方式と詳細設定は、変更があれば終了時に、実行ファイルと同じ場所の
`hashchk-gui.ini` に保存します。変更がなければ読み込むだけで、何も書き込みません。

一覧は選択したフォルダの直下に保存し、パスはそのフォルダからの相対パスで記録します。
保存できるのは、フォルダを指定したときだけです。複数のフォルダを指定すると、それぞれに保存します。
照合、更新、削除済みの記録の消去も、複数のフォルダをまとめて指定できます。

一覧とファイルの両方を書き換えられると、改ざんを検出できません。
改ざんに備えるときは、一覧の控えを別の場所に残してください。

## ビルド

Rust 1.88以上とCコンパイラが必要です。GUIにはC++コンパイラとCMakeも必要です。
Debian 13標準のRust（1.85）ではビルドできないので、rustupかtrixie-backportsを使います。

Debian 13（amd64、ARM64）:

```
sudo apt install build-essential cmake pkg-config \
  libx11-dev libxext-dev libxft-dev libxinerama-dev libxcursor-dev \
  libxrender-dev libxfixes-dev libpango1.0-dev
cargo build --release --locked                    # CUIだけ
cargo build --release --locked -p hashchk-gui     # GUI
```

Windows 11（Visual Studio Build Tools の「C++によるデスクトップ開発」とCMakeを入れておく）:

```
cargo build --release --locked
cargo build --release --locked -p hashchk-gui
```

`target/release` に実行ファイルができます。

## テスト

```
cargo test --locked
```

CPUの専用命令を使わない実装でも同じ結果になることは、次で確かめられます。

```
RUSTFLAGS='--cfg sha2_backend="soft" --cfg sha1_backend="soft"' cargo test --locked --target-dir target/soft
```

別のCPUやOS向けの実行ファイルは、`HASHCHK_RUNNER` に起動方法を入れて試せます。

```
HASHCHK_RUNNER="qemu-aarch64-static -cpu cortex-a55 -L /usr/aarch64-linux-gnu ./hashchk" cargo test --test cli
```

## 構成

| 場所 | 内容 |
| --- | --- |
| `crates/core` | 処理本体。`unsafe` は `platform.rs` だけ |
| `crates/cli` | CUI |
| `crates/gui` | GUI（FLTK） |

## ライセンス

hashchk のコードは MIT ライセンスです（`LICENSE.txt`）。
実行ファイルに組み込まれる外部のソフトウェアのライセンスは `THIRD-PARTY-LICENSES.txt` にあります。
実行ファイルを配るときは、両方のファイルを添えてください。
hashchk is based in part on the work of the FLTK project (https://www.fltk.org).
