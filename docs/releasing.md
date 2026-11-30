# 发布 macOS 版本

本项目从 GitHub 的 Git 标签提供 Cargo 源码安装，从 GitHub Releases 提供预编译安装。未发布到 crates.io。两种方式安装同一个 CLI；安装脚本不启动服务，也不需要管理员权限。

1. 更新 `Cargo.toml` 和 `Cargo.lock` 中的版本，提交到 `main`。运行 `cargo fmt --check`、`cargo clippy --locked --all-targets -- -D warnings`、`cargo test --locked` 和 `python3 -I tests/installer.py`。交互式 SSH 回归另见 [架构文档](architecture.md)。
2. 在要发布的提交上创建并推送稳定标签（例如 `git tag -a v0.1.0 -m 'Release v0.1.0'`，再 `git push origin v0.1.0`）。不要重用已发布的标签。
3. [release.yml](../.github/workflows/release.yml) 在 macOS 上检查标签和包版本一致，然后测试、为 `aarch64-apple-darwin` 和 `x86_64-apple-darwin` 构建并校验架构。最后一次性创建对应的 Release，包含两个**独立的 Mach-O 二进制**、`SHA256SUMS` 和 `install.sh`。使用 GitHub 自带的 `GITHUB_TOKEN`；需要允许 Actions 为该仓库创建 Release，不需要 crates.io token。
4. 查看 `gh run list --workflow release.yml`、`gh run view <id> --log-failed` 和 `gh release view <tag>`。发布后在临时安装目录测试 README 的 curl 命令，并用 `--version` 验证；不要为了冒烟测试运行 `serve`（它会配置当前 Mac）。

**重试已有标签：** 如果标签已推送，但工作流自身的错误阻止了 Release 创建，先修复 `main` 上的工作流，再运行 `gh workflow run release.yml --ref main -f tag=v0.2.1`（替换为要重试的标签）。工作流使用 `main` 的发布脚本，检出并构建原标签的源码；不移动标签，不覆盖已有 Release。

**托管 runner 不可用时的手工发布：**在受信任的 macOS 构建机上检出同一标签，安装上述两个 Rust targets，按工作流里的 build/`shasum` 步骤生成 `dist/`。检查 `lipo -archs`、校验和和原生架构 `--version` 后，从该仓库执行 `gh release create <tag> dist/* --verify-tag --generate-notes`。如果 Release 已存在，先检查现有资产并解决原因，不覆盖或替换已发布文件。

SHA-256 用于检查下载完整性，不是独立签名；安装者仍需信任本仓库、版本标签和 GitHub Release。发布资产未作 Developer ID 签名或公证。
