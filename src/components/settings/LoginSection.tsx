import { useState } from "react";
import { toast } from "sonner";
import { api } from "../../lib/tauri";
import { toApiError } from "../../lib/asyncAction";
import { AuthStatus } from "../AuthStatus";

interface LoginSectionProps {
  active: boolean;
}

export function LoginSection({ active }: LoginSectionProps) {
  const [importing, setImporting] = useState(false);

  async function handleImportCookies() {
    setImporting(true);
    try {
      const path = await api.pickCookiesFile();
      await api.importCookiesPath(path);
      toast.success("Cookies 已导入");
    } catch (err) {
      const { message, kind } = toApiError(err);
      if (kind !== "cancelled") {
        toast.error(message);
      }
    } finally {
      setImporting(false);
    }
  }

  return (
    <section
      id="settings-section-login"
      className={`m-section${active ? " active" : ""}`}
      hidden={!active}
      aria-labelledby="settings-title-login"
    >
      <h2 className="m-section-title" id="settings-title-login">
        B 站登录
      </h2>
      <div className="mcard">
        <div className="set-row">
          <div className="set-label">
            <div className="set-name">B 站账号</div>
            <div className="set-desc">登录后可下载大会员专属清晰度</div>
          </div>
          <div className="auth-settings">
            <AuthStatus />
          </div>
        </div>
        <div className="set-row">
          <div className="set-label">
            <div className="set-name">手动导入 cookies</div>
            <div className="set-desc">
              支持 Netscape 格式 cookies.txt；若网页登录失败可手动导入。
            </div>
          </div>
          <div className="set-control">
            <button
              type="button"
              className="btn btn-outline"
              onClick={() => void handleImportCookies()}
              disabled={importing}
            >
              {importing ? "导入中…" : "导入 cookies.txt"}
            </button>
          </div>
        </div>
      </div>
    </section>
  );
}
