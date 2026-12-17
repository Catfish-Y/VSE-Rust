#!/usr/bin/env bash
# 回填提交助手：仅当给定文件有变化时提交并推送；推送失败 fetch + rebase 重试 3 次。
# rebase 冲突（清单被并发更新）视为放弃（退出 0），等待方会读到新清单。
# 用法: commit-backfill.sh <commit-message> <target-branch> <file>...
set -euo pipefail
msg="$1"
target="$2"
shift 2
if [ -z "$(git status --porcelain -- "$@")" ]; then
  echo "清单无变化，跳过提交"
  exit 0
fi
git config user.name "github-actions[bot]"
git config user.email "41898282+github-actions[bot]@users.noreply.github.com"
git add -- "$@"
git commit -m "$msg"
for i in 1 2 3; do
  if git push origin "HEAD:$target"; then exit 0; fi
  git fetch origin "$target"
  if ! git rebase "origin/$target"; then
    git rebase --abort || true
    echo "rebase 冲突（清单已被并发更新），放弃本次回填"
    exit 0
  fi
done
echo "推送重试耗尽"
exit 1
