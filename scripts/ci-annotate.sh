# 供 workflow 的 bash 步骤在开头 source：
#   source scripts/ci-annotate.sh
#   run_annotated "步骤名" <command> [args...]
#
# 捕获命令输出；失败时把末尾 40 行以 ::error:: 注解回写
# （GitHub job 日志下载 API 需 admin 权限，annotations 可公开读取）。
run_annotated() {
  local label="$1"
  shift
  local log code=0 line
  log="$(mktemp)"
  "$@" 2>&1 | tee "$log" || code=$?
  if [ "$code" -ne 0 ]; then
    while IFS= read -r line; do
      line="${line//%/%25}"
      [ -n "$line" ] && printf '::error::%s\n' "$line"
    done < <(tail -n 40 "$log")
    printf '::error::%s 失败（退出码 %s）\n' "$label" "$code"
    rm -f "$log"
    exit "$code"
  fi
  rm -f "$log"
}
