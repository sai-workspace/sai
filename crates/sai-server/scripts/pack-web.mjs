import { execFileSync } from "node:child_process";
import { mkdtempSync, renameSync, rmSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const server = fileURLToPath(new URL("../", import.meta.url));
const web = join(server, "../../apps/web");
const mobile = join(server, "../../../sai-mobile");
const assets = join(server, "assets");
const stage = mkdtempSync(join(assets, "stage-"));
const archive = join(stage, "sites.tar.gz");

try {
  // 1. 【网关】【网页构建】隔离两个站点的输出，排除旧版本残留资源
  execFileSync("pnpm", ["build", "--outDir", join(stage, "web")], {
    cwd: web, stdio: "inherit",
  });
  execFileSync("pnpm", ["export:h5", join(stage, "m")], {
    cwd: mobile, stdio: "inherit",
  });
  // 2. 【网关】【资源打包】固定文件顺序、时间和属主，构建成功后替换内嵌包
  execFileSync("tar", [
    "--sort=name", "--mtime=@0", "--owner=0", "--group=0", "--numeric-owner",
    "-czf", archive, "-C", stage, "web", "m",
  ]);
  renameSync(archive, join(assets, "sites.tar.gz"));
} finally {
  rmSync(stage, { recursive: true, force: true });
}
