#!/usr/bin/env bash
# 组装并封包 lingcode-fnos .fpk（x86_64）
# 用法：
#   bash scripts/build-fpk.sh --binary <lingcode-fnos-server> --ling-dir <lingcode 目录> \
#        --web-dir <web/dist> [--fnpack <fnpack 路径>] [--version 0.1.0] [--out-dir dist]
# 说明：--ling-dir 指向官方 lingcode-linux-x64.tar.gz 解压出的完整 lingcode/ 目录（不能只取单文件）。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="lingcode-fnos"
BINARY=""
LING_DIR=""
WEB_DIR=""
FNPACK_BIN="${FNPACK:-}"
VERSION=""
OUT_DIR="${ROOT}/dist"

while [ $# -gt 0 ]; do
    case "$1" in
        --binary) BINARY="${2:?}"; shift 2 ;;
        --ling-dir) LING_DIR="${2:?}"; shift 2 ;;
        --web-dir) WEB_DIR="${2:?}"; shift 2 ;;
        --fnpack) FNPACK_BIN="${2:?}"; shift 2 ;;
        --version) VERSION="${2:?}"; shift 2 ;;
        --out-dir) OUT_DIR="${2:?}"; shift 2 ;;
        -h|--help) sed -n '2,8p' "$0"; exit 0 ;;
        *) echo "未知参数：$1" >&2; exit 2 ;;
    esac
done

[ -n "${BINARY}" ] && [ -f "${BINARY}" ] || { echo "缺少 --binary（Rust 后端二进制）" >&2; exit 1; }
[ -n "${LING_DIR}" ] && [ -x "${LING_DIR}/lingcode" ] || { echo "缺少 --ling-dir（完整的 Ling 官方 lingcode/ 目录）" >&2; exit 1; }
[ -n "${WEB_DIR}" ] && [ -f "${WEB_DIR}/index.html" ] || { echo "缺少 --web-dir（前端构建产物 web/dist）" >&2; exit 1; }

if [ -z "${VERSION}" ]; then
    VERSION="$(sed -n 's/^version[[:space:]]*=[[:space:]]*//p' "${ROOT}/packaging/manifest" | head -n 1 | tr -d ' \r')"
fi
[ -n "${VERSION}" ] || VERSION="0.1.0"

if [ -z "${FNPACK_BIN}" ]; then
    if command -v fnpack >/dev/null 2>&1; then
        FNPACK_BIN="$(command -v fnpack)"
    else
        echo "未找到 fnpack：请用 --fnpack 指定，或安装官方 fnpack（https://static2.fnnas.com/fnpack/fnpack-1.3.3-linux-amd64）" >&2
        exit 1
    fi
fi

STAGE_PARENT="${ROOT}/build/stage"
STAGE="${STAGE_PARENT}/${APP_NAME}"
rm -rf "${STAGE_PARENT}"
mkdir -p "${STAGE_PARENT}" "${OUT_DIR}"

# 1. 复制打包骨架（manifest / cmd / config / wizard / app/ui / 图标）
cp -a "${ROOT}/packaging/." "${STAGE}/"

# 2. 程序文件
mkdir -p "${STAGE}/app/bin" "${STAGE}/app/runtime" "${STAGE}/app/extensions/permission-gate"
cp "${BINARY}" "${STAGE}/app/bin/lingcode-fnos-server"
chmod 755 "${STAGE}/app/bin/lingcode-fnos-server"

cp -a "${LING_DIR}" "${STAGE}/app/runtime/lingcode"
chmod 755 "${STAGE}/app/runtime/lingcode/lingcode"
[ -f "${STAGE}/app/runtime/lingcode/bin/rg" ] && chmod 755 "${STAGE}/app/runtime/lingcode/bin/rg"
[ -f "${STAGE}/app/runtime/lingcode/bin/fd" ] && chmod 755 "${STAGE}/app/runtime/lingcode/bin/fd"

# 3. 前端静态产物 www/
mkdir -p "${STAGE}/app/www"
cp -a "${WEB_DIR}/." "${STAGE}/app/www/"
find "${STAGE}/app/www" -name '.DS_Store' -delete 2>/dev/null || true
# 占位符必须保留在 index.html 里，由后端按 base-path 注入
grep -q '"__BASE_PATH__"' "${STAGE}/app/www/index.html" || { echo "www/index.html 缺少 \"__BASE_PATH__\" 占位符" >&2; exit 1; }

# 4. 权限扩展
cp "${ROOT}/extensions/permission-gate/index.ts" "${STAGE}/app/extensions/permission-gate/index.ts"

# 5. manifest 版本号 + 脚本 CRLF/权限 + JSON/PNG 自检
sed -i -E "s/^(version[[:space:]]*=).*/\1 ${VERSION}/" "${STAGE}/manifest"
find "${STAGE}/cmd" -type f -exec sed -i 's/\r$//' {} +
for f in "${STAGE}"/cmd/*; do chmod 755 "$f"; bash -n "$f"; done
find "${STAGE}" -name '.DS_Store' -delete 2>/dev/null || true

python3 - "${STAGE}" "${VERSION}" <<'PY'
import json, os, struct, sys, zlib
stage, version = sys.argv[1], sys.argv[2]

def check_png(path, size=None):
    data = open(path, "rb").read()
    assert data[:8] == b"\x89PNG\r\n\x1a\n", f"{path}: 不是有效 PNG"
    pos, idat, w, h = 8, bytearray(), 0, 0
    while pos < len(data):
        (ln,) = struct.unpack(">I", data[pos:pos+4])
        ct = data[pos+4:pos+8]; cd = data[pos+8:pos+8+ln]
        (crc,) = struct.unpack(">I", data[pos+8+ln:pos+12+ln])
        assert (zlib.crc32(ct + cd) & 0xFFFFFFFF) == crc, f"{path}: CRC 失败"
        if ct == b"IHDR": w, h = struct.unpack(">II", cd[:8])
        elif ct == b"IDAT": idat.extend(cd)
        pos += 12 + ln
    assert w > 0 and h > 0 and len(zlib.decompress(bytes(idat))) > w * h, f"{path}: 解压失败"
    if size: assert (w, h) == (size, size), f"{path}: 尺寸 {(w,h)} != {(size,size)}"
    return w, h

for rel in ["manifest", "cmd/main", "app/bin/lingcode-fnos-server", "app/runtime/lingcode/lingcode",
            "app/extensions/permission-gate/index.ts", "app/www/index.html", "app/ui/config"]:
    assert os.path.exists(os.path.join(stage, rel)), f"缺少 {rel}"
for rel in ["config/privilege", "config/resource", "app/ui/config", "wizard/install", "wizard/uninstall"]:
    json.load(open(os.path.join(stage, rel), encoding="utf-8"))
for rel in ["ICON.PNG", "ICON_256.PNG"]:
    check_png(os.path.join(stage, rel))
check_png(os.path.join(stage, "app/ui/images/icon_64.png"), 64)
check_png(os.path.join(stage, "app/ui/images/icon_256.png"), 256)
uic = json.load(open(os.path.join(stage, "app/ui/config"), encoding="utf-8"))[".url"]
key = next(iter(uic))
assert key == "lingcode-fnos.Application", key
assert uic[key]["gatewaySocket"] == "app.sock" and uic[key]["gatewayPrefix"] == "/app/lingcode-fnos", uic[key]
manifest = open(os.path.join(stage, "manifest"), encoding="utf-8").read()
assert f"version" in manifest and version in manifest
assert "service_port" not in manifest and "checkport" in manifest and "false" in manifest
priv = json.load(open(os.path.join(stage, "config/privilege"), encoding="utf-8"))
assert priv["defaults"]["run-as"] == "root", priv
print("打包自检通过：JSON / PNG / manifest / ui/config / privilege")
PY

# 6. fnpack 封包（不签名；应用中心可手动安装）
echo "开始封包：fnpack build（${FNPACK_BIN}）"
(cd "${STAGE_PARENT}" && "${FNPACK_BIN}" build -d "${APP_NAME}" --nosign)
FPK_FOUND="$(find "${STAGE_PARENT}" -maxdepth 3 -name '*.fpk' -type f | head -n 1)"
[ -n "${FPK_FOUND}" ] || { echo "fnpack 未生成 .fpk 文件" >&2; exit 1; }

OUT="${OUT_DIR}/${APP_NAME}_${VERSION}_x86.fpk"
mv -f "${FPK_FOUND}" "${OUT}"
( cd "${OUT_DIR}" && sha256sum "$(basename "${OUT}")" > SHA256SUMS.txt )
echo "生成安装包：${OUT} ($(stat -c %s "${OUT}") 字节)"
cat "${OUT_DIR}/SHA256SUMS.txt"
