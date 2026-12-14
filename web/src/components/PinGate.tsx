import { useState, type FormEvent } from "react";
import { ApiError, verifyAuth } from "../api";

interface PinGateProps {
  appName: string;
  appVersion: string;
  initialError?: string | null;
  onAuthenticated: () => void;
}

export function PinGate({
  appName,
  appVersion,
  initialError,
  onAuthenticated,
}: PinGateProps) {
  const [pin, setPin] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(initialError ?? null);

  const handleSubmit = async (event: FormEvent) => {
    event.preventDefault();
    const trimmed = pin.trim();
    if (!trimmed || submitting) return;

    setSubmitting(true);
    setError(null);
    try {
      await verifyAuth(trimmed);
      setPin("");
      onAuthenticated();
    } catch (err) {
      if (err instanceof ApiError && err.status === 401) {
        setError("Mã PIN không đúng. Vui lòng thử lại.");
      } else if (err instanceof Error) {
        setError(err.message);
      } else {
        setError("Không thể xác thực lúc này.");
      }
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="center-screen">
      <div className="pin-card">
        <div className="pin-brand">
          <img className="pin-logo" src="/favicon.svg" alt={appName} />
          <div>
            <h1 className="pin-title">{appName}</h1>
            <p className="pin-subtitle">
              v{appVersion} · Nhập mã PIN để truy cập
            </p>
          </div>
        </div>

        {error && (
          <div className="banner banner--error" style={{ margin: 0 }}>
            <span>{error}</span>
          </div>
        )}

        <form className="pin-form" onSubmit={handleSubmit}>
          <div className="field-group">
            <label className="field-label" htmlFor="pin-input">
              Mã PIN truy cập
            </label>
            <input
              id="pin-input"
              className="text-input"
              type="password"
              inputMode="text"
              autoComplete="current-password"
              autoFocus
              placeholder="Nhập PIN..."
              value={pin}
              onChange={(e) => setPin(e.target.value)}
              disabled={submitting}
            />
          </div>

          <button
            type="submit"
            className="btn btn--primary"
            disabled={submitting || pin.trim().length === 0}
          >
            {submitting ? "Đang kiểm tra..." : "Mở khóa"}
          </button>
        </form>
      </div>
    </div>
  );
}
