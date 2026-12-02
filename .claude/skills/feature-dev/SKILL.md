---
name: feature-dev
description: GitHub issue を受け取り、issue の確認 → 影響範囲の調査 → 計画 → 観点別の Opus サブエージェントによる計画レビュー → TDD での実装 → 観点別の実装レビュー → PR 作成 → CI が green になるまでの監視、を一貫して行う。ユーザーが「#79 をやって」「issue 78 に対応して」「この issue を実装して PR を出して」のように issue 番号や URL を示して実装を頼んだときは、"feature-dev" と言われなくても必ずこのスキルを使う。
---

# feature-dev: issue を実装して PR を出し、CI が green になるまで見届ける

このスキルは issue 1 件を受け取り、PR の CI がすべて green になるまで（CI 対象外の PR なら PR を出すまで）を担当する。
各段階でユーザーに確認を取りに戻る必要はない。止まるのは「止まるとき」の節に書いた場合だけ。

CLAUDE.md の規約（worktree で作業する、`nix develop --command` を付けて cargo を実行する、TDD、Conventional Commits を英語で書く、PR の後は CI を監視する）はこのスキルより優先する。このスキルはそれらを一連の手順にまとめたもの。

進み具合が分かるよう、最初に TaskCreate などのタスク管理ツールで次の 8 段階を登録しておくとよい。

## 1. issue を確認する

### 対象リポジトリ

issue・PR・CI はこのリポジトリの upstream（フォークならフォーク元）にある。最初に 1 回だけ求め、以降の `<upstream>` に使う。

```bash
gh repo view --json nameWithOwner,parent --jq 'if .parent then .parent.owner.login + "/" + .parent.name else .nameWithOwner end'
```

upstream のチェックアウトでは自分自身（例: `myuron/kugutsu`）、フォークでは直接の親が出る。引数無しの `gh repo view` が `upstream` という名前の git リモートや `gh repo set-default` で upstream に解決されても、upstream の `parent` は無いので結果は同じになる。何も出なければ（認証切れ、origin が GitHub でない、など）進めずに原因を調べ、解決できなければユーザーに相談する。以降、issue・PR・CI を扱う `gh` コマンド（`gh issue` / `gh pr` / `gh run`）には必ず `-R <upstream>` を付ける。付けないと、フォークでは issue が無効なフォーク自身や、CI の走らないフォーク側を見てしまう。

### issue を読む

```bash
gh issue view -R <upstream> <番号> --json number,title,state,body,comments
```

- 本文だけでなくコメントも読む。後から仕様が変わっていることがある
- `--comments` オプションは使わない。stdout が端末でないとコメントだけを出力するので、コメントの無い issue では本文ごと何も出ない
- 本文に `Part of #74` のような親 issue や関連 issue があれば、それも上と同じコマンドで読み、この issue が全体のどの部分を受け持つかを把握する
- 受け入れ条件（何ができれば完了か）を箇条書きで書き出す。issue に明記がなければ本文から読み取って作る。これが後の計画とレビューの基準になる

## 2. 作業ディレクトリを用意し、影響範囲を調べる

upstream の最新の main から worktree を作る。フォークでは `origin` の main が upstream より遅れていることがあるので、`origin` からは作らない。ブランチ名は `feat/<短い説明>` や `fix/<短い説明>` のように変更の種類に合わせる。

```bash
git fetch https://github.com/<upstream>.git main && git worktree add ../kugutsu-<branch> -b <branch> FETCH_HEAD
```

fetch と worktree の作成は 1 行で続けて実行する。間に別の fetch が入ると `FETCH_HEAD` が書き換わるため。

以降の作業はすべてこの worktree のディレクトリで行う（Bash では絶対パスか `cd` を使う）。

影響範囲の調査では次を明らかにする。

- 変更が必要なファイル・モジュール・型・関数
- その変更を呼んでいる側、変更の影響を受ける既存機能
- 似たことをしている既存コード（流用できる仕組みや、合わせるべき書き方）
- 既存テストの置き場所と書き方（特に gpui のビューのテスト）

範囲が広く多くのファイルを読む必要があるときは Explore エージェントに任せ、結論だけを受け取る。

## 3. 計画を立てる

計画をスクラッチパッド（なければ `/tmp`）に `plan-issue-<番号>.md` として書く。リポジトリには入れない。レビュアーはこのファイルを読むので、計画だけで内容が分かるように書く。

```markdown
# Issue <upstream>#<番号>: <タイトル>

## 受け入れ条件
- [ ] ...（issue から抜き出したもの。後で PR 本文と照らし合わせる）

## 方針
（どう実現するか。検討して捨てた案があれば、捨てた理由も一言）

## 変更点
- `src/...`: 何をどう変えるか
- ...

## テスト（TDD で書く順に）
1. `<モジュール>::<テスト名>`: 何を確かめるか
2. ...

## リスクと未決事項
- ...
```

## 4. 計画を観点別にレビューしてもらい、must が 0 になるまで直す

次の 4 観点それぞれに、Opus のサブエージェントを 1 つずつ立てる（Agent ツールで `model: "opus"`、`subagent_type: "general-purpose"`）。観点ごとに別のエージェントにするのは、1 つのエージェントに全部見させると目立つ問題に引っぱられて他の観点が浅くなるため。4 つは独立しているので、1 つのメッセージで並列に起動する。

1. **要件の網羅性**: issue の要求と受け入れ条件をすべて満たすか。issue にないことまでやっていないか
2. **設計・アーキテクチャ**: 既存の構造や書き方と整合するか。責務の分け方は妥当か。もっと単純な案はないか
3. **テスト戦略**: テストで振る舞いを十分に確かめられるか（境界値・異常系・gpui のビュー操作）。TDD の順番で書けるか
4. **リスク・影響範囲**: 既存機能を壊さないか。互換性、Linux と macOS の差、性能、並行性

各エージェントへの依頼文は `references/review-prompts.md` の「計画レビュー」のテンプレートを使う。指摘は **must / should / nit** で返してもらう。

指摘の扱い:

- **must**: すべて対応する。ただしレビュアーの誤解だと考えるときは、計画に理由を書き足して次のラウンドで反論してよい（レビュアーが納得すれば must は消える）
- **should**: 原則として取り入れる。取り入れない場合は理由を記録しておく
- **nit**: 余裕があれば取り入れる

計画を直したら、**4 観点すべて**をもう一度レビューしてもらう。ある観点への修正が別の観点の問題を生むことがあるため。2 ラウンド目以降は、前のラウンドの指摘とその対応（取り入れた／理由を付けて見送った）を依頼文に含める。こうすると見送った should が毎回蒸し返されず、レビュアーは新しい問題に集中できる。

全観点で must が 0 になったら次へ進む。各ラウンドの must / should / nit の件数を控えておき、PR 作成後の報告に使う。

## 5. TDD で実装する

計画の「テスト」の順に、CLAUDE.md の手順どおり進める。

1. テストを書く
2. テストを実行し、期待どおりに失敗することを確かめる（コンパイルエラーや `todo!()` による失敗でもよい）
3. テストが通る最小限の実装をする
4. テストを実行し、通ることを確かめる
5. 必要ならリファクタリングし、再びテストが通ることを確かめる

- cargo は必ず `nix develop --command` を付けて実行する（例: `nix develop --command cargo test --all-targets <テスト名>`）。付けないとリンクエラーになる
- gpui のビューの振る舞いも `gpui::TestAppContext` / `VisualTestContext` でテストする
- 実装中に計画の誤りに気づいたら、計画ファイルを直してから進める。大きく方針が変わった場合は手順 4 に戻ってレビューを受け直す
- 意味のあるまとまりごとにコミットする。メッセージは Conventional Commits で、件名・本文とも英語

## 6. 実装とテストを観点別にレビューしてもらい、must が 0 になるまで直す

手順 4 と同じやり方で、次の 4 観点のサブエージェント（Opus）を並列に立てる。依頼文は `references/review-prompts.md` の「実装レビュー」のテンプレートを使う。

レビュー対象は、upstream の最新の main からの差分 `git diff <upstream-main>...HEAD`。各ラウンドで依頼する直前に worktree で次を実行し、出た SHA を `<upstream-main>` としてテンプレートに埋める。レビュアーに fetch させないのは、4 体が同じ worktree の `FETCH_HEAD` を同時に書き換え合わないようにするため。

```bash
git fetch https://github.com/<upstream>.git main && git rev-parse FETCH_HEAD
```

1. **正しさ・バグ**: ロジックの誤り、エッジケース、エラー処理、並行性、パニックの可能性
2. **テストの質**: テストが本当に振る舞いを確かめているか。抜けている場合、壊れやすいテスト、実装の詳細に依存しすぎたテスト
3. **可読性・保守性**: 命名、重複、Rust らしい書き方、不要な複雑さ、既存コードとの一貫性
4. **計画・issue との整合**: 合意した計画どおりか。受け入れ条件をすべて満たすか。計画にない変更が紛れていないか

指摘の扱いと再レビューの進め方は手順 4 と同じ。修正もテストから書く（バグの指摘なら、まずそのバグを再現するテストを書く）。修正後は 4 観点すべてを再レビューする。

全観点で must が 0 になったら次へ進む。

## 7. PR を出す

push の前に、CI と同じチェックを worktree で通す。

```bash
nix develop --command cargo fmt --all --check
nix develop --command cargo clippy --all-targets --locked -- -D warnings
nix develop --command cargo test --all-targets --locked
nix flake check
```

すべて通ったら push する。

```bash
git push -u origin <branch>
```

PR の head に使う push 先の owner を `origin` から求め、`<push-owner>` とする。

```bash
gh repo view "$(git remote get-url origin)" --json owner --jq .owner.login
```

- フォークなら自分のアカウント、upstream のチェックアウトなら upstream の owner が出る
- ここでは引数無しの `gh repo view` を使わない。`upstream` という名前の git リモートや `gh repo set-default` があると upstream の owner を返し、push 先と食い違う
- 何も出なければ（認証切れ、origin が GitHub でない、など）進めずに原因を調べ、解決できなければユーザーに相談する

PR を作る。

```bash
gh pr create -R <upstream> --head <push-owner>:<branch> --title "<Conventional Commits 形式の英語の件名> (#<issue番号>)" --body-file <本文ファイル>
```

gh の `--head <owner>:<branch>` は organization 所有のフォークを扱えない（「止まるとき」を参照）。

PR 本文は英語で、次の形にする。

```markdown
Closes #<issue番号>.   ← 親 issue があれば先頭に "Part of #<親>. Closes #<番号>."

## Summary

（何を・なぜ変えたか。ユーザーから見た振る舞い、API の形、決めた仕様と未決事項）

## Tests

- `<モジュール>`: 何を確かめたか
- ...

🤖 Generated with [Claude Code](https://claude.com/claude-code)
```

## 8. CI を監視し、すべて green（または CI 対象外）なら完了

```bash
gh pr checks -R <upstream> <PR番号> --watch
```

すべてのジョブが終わるまで見届ける。

- **CI 対象外の PR**（変更ファイルがすべて、base ブランチの `.github/workflows/ci.yml` の `paths-ignore` に当たる）: CI は起動せず、`gh pr checks` は no checks reported で終わる。完了とし、下の「すべて green」と同じ項目に加えて、CI が起動しなかったことと理由を報告する
  - 変更ファイルは `gh api repos/<upstream>/pulls/<PR番号>/files --paginate --jq '.[] | .filename, (.previous_filename // empty)'` で求める。GitHub はリネームの移動元も判定に使うので、移動先しか出さない `gh pr diff --name-only` は使わない
  - 変更ファイルを求められなければ、CI 対象の PR として扱う
- **CI 対象の PR なのに no checks reported と出る**: ランの登録待ち。少し待ってから再び監視する
  - 10 分待ってもランが現れなければ、マージコンフリクト（`gh pr view -R <upstream> <PR番号> --json mergeable`）と、ワークフローの承認待ち（`gh run list -R <upstream> --commit <head SHA> --json status,conclusion` に `action_required` がある。head SHA は `gh pr view -R <upstream> <PR番号> --json headRefOid --jq .headRefOid`）を調べる。解消できなければ「止まるとき」に従う
- **失敗したジョブがある**: `gh run view -R <upstream> <run-id> --log-failed` でログを読み、原因を調べる
  - 変更が原因なら、ローカルで直して手順 7 のチェックを通してから push し、再び監視する
  - 不安定なテストや CI 側の一時的な問題など変更と関係のない失敗なら、そう判断した根拠をユーザーに伝える（再実行は `gh run rerun -R <upstream> <run-id> --failed`）
  - upstream への書き込み権限が無く再実行できなければ、再実行はせず、そのことも伝える
- **すべて green**: 完了。ユーザーに次を報告する
  - PR の URL
  - 受け入れ条件ごとの対応状況
  - 計画レビュー・実装レビューのラウンド数と、見送った should とその理由
  - 未決事項（issue に書かれていた open question や、実装中に決めた仕様）

PR はマージしない。マージはユーザーが行う。worktree はマージ後に `git worktree remove` で片付けるので、ここでは残しておく。

## 止まるとき

次の場合は進めずにユーザーに相談する。

- issue の要求が曖昧で、解釈によって実装が大きく変わる
- issue の要求が既存の設計と衝突し、issue の範囲を超えた変更が必要になる
- レビューが 5 ラウンドを超えても must が 0 にならない（指摘が堂々巡りしている、レビュアー同士の要求が矛盾しているなど）
- CI の失敗が変更と関係なく、自分では直せない
- CI 対象の PR なのに 10 分待ってもランが現れず、原因（マージコンフリクト、ワークフローの承認待ちなど）を解消できない
- `<upstream>` や `<push-owner>` を求めるコマンドが何も出さず、原因を解決できない
- 手順 7 の PR 作成が、`--head <owner>:<branch>` で organization 所有のフォークを扱えないために失敗した
