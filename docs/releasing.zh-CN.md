# 发布 macOS 版本

[English](releasing.md) · 简体中文 · [项目首页](../README.zh-CN.md)

推送一个新的稳定版本标签即可发布：GitHub Actions 先测试并创建含 macOS 二进制的 GitHub Release，成功后再把同一提交发布到 crates.io。不需要在本地再运行 `cargo publish`。

## 首次配置

- 在 [crates.io 的 API Tokens 页面](https://crates.io/settings/tokens)创建发布 token。首次发布需要允许创建新 crate；后续只需允许发布 `cc-remote-clip` 的新版本。
- 在 GitHub 仓库 **Settings → Secrets and variables → Actions → New repository secret** 中将 token 保存为 `CARGO_REGISTRY_TOKEN`。不要把 token 写进仓库。工作流只在上传 crate 的步骤读取它；创建 GitHub Release 仍使用仓库自带的 `GITHUB_TOKEN`，需要 `contents: write` 权限。

## 发布一个新版本

1. 同步更新 `Cargo.toml` 和 `Cargo.lock` 中的包版本。运行 `cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked` 和 `python3 -I tests/installer.py`。交互式 SSH 回归另见[架构文档](architecture.zh-CN.md)。提交改动后，在干净工作区运行 `cargo publish --locked --registry crates-io --dry-run` 验证打包，不会上传。
2. 将变更合入 `main` 后，在要发布的提交上创建并推送新标签。以下以 `0.2.2` 为例；实际发布时请换成尚未使用的版本号：

   ```sh
   git tag -a v0.2.2 -m 'Release v0.2.2'
   git push origin v0.2.2
   ```

3. [release.yml](../.github/workflows/release.yml) 核对标签与包版本、运行测试、为 Apple Silicon 和 Intel 构建并检查架构，然后创建 GitHub Release（两个独立的 Mach-O 二进制、`SHA256SUMS` 和 `install.sh`）。只有 Release 成功后，`Publish to crates.io` 任务才检出同一提交并运行 `cargo publish --locked --registry crates-io`。触发入口是推送标签，不要提前在 Releases 页面手工创建同名 Release。
4. 可在 **Actions → macOS release** 查看进度，也可用 `gh run list --workflow release.yml` 或 `gh run view <id> --log-failed`。发布后可以在 Mac 上用 [中文安装说明](../README.zh-CN.md#安装)中的 Cargo 或 curl 命令安装，再用 `cc-remote-clip --version` 验证；不要为了冒烟测试运行不带参数的 `cc-remote-clip`（它会配置当前 Mac）。

## 失败重试与本地发布

- **GitHub Release 成功，只有 crates.io 上传失败**：先确认该版本未发布，修复 token 等问题后，在原 Actions 运行中选择 **Re-run failed jobs**，不用重新创建 Release。已发布的 crate 版本不能覆盖，不要重用或移动已发布的标签。
- **标签已推送，Release 尚未创建**：可修复 `main` 上的工作流，再运行 `gh workflow run release.yml --ref main -f tag=<tag>`，将 `<tag>` 替换为仓库根目录含有 `install.sh` 的版本标签。默认只重试 GitHub Release；如果标签本身已配置 crates.io 发布且是未上传的新版本，可加 `-f publish_crates_io=true`。
- **改为本地发布 crate**：在 Mac 上检出同一发布提交，确认工作区干净、该版本尚未上传且没有并发发布任务。执行 `cargo login --registry crates-io` 完成认证，然后运行 `cargo publish --locked --registry crates-io`。
- **托管 runner 不可用时手工发布二进制**：在受信任的 macOS 构建机上检出同一标签，安装 `aarch64-apple-darwin` 和 `x86_64-apple-darwin` 两个 Rust targets，按工作流里的 build/`shasum` 步骤生成 `dist/`。检查 `lipo -archs`、校验和和原生架构 `--version` 后，执行 `gh release create <tag> dist/* --verify-tag --generate-notes`。这不会触发上述 crate 发布任务。若 Release 已存在，不要覆盖或替换已发布文件。

SHA-256 用于检查下载完整性，不是独立签名；安装者仍需信任本仓库、版本标签和 GitHub Release。发布资产未作 Developer ID 签名或公证。
