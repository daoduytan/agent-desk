# Thiết kế Đóng gói Bộ cài macOS (`.app` / `.dmg`) & Tự cập nhật trong App qua GitHub Releases

- **Ngày:** 2026-12-22
- **Repo:** `agent-desk-with-rust`
- **Phạm vi:** 2 phần liên kết chặt chẽ trong cùng bản thiết kế:
  1. **Phần 1 — Đóng gói macOS Apple Silicon & Chạy độc lập ngoài Terminal:** Tạo `Agent Desk.app`, bộ cài kéo-thả `.dmg`, gói `.zip` cho tự cập nhật, manifest `latest.json`, icon `.icns` sắc nét từ `web/public/favicon.svg`, tùy chọn `--install` cục bộ và bước nạp `PATH` login shell khi khởi chạy GUI.
  2. **Phần 2 — Kiểm tra & Tự cập nhật 1 chạm trong App (GitHub Releases):** Lõi `updater` thuần trong `crates/core`, `ReqwestUpdateTransport` trong `crates/server`, cấu hình & giao diện cập nhật GPUI trong `crates/app`, xác minh SHA-256 và thay thế bundle an toàn có rollback + tự khởi động lại.

---

## 1. Mục tiêu & Lý do (Intent & Why)

Hiện tại `Agent Desk` chỉ chạy qua `cargo run --bin agent-desk` từ Terminal. Người dùng muốn:
- Cài đặt `Agent Desk` như một ứng dụng macOS bình thường trong `/Applications` (có icon riêng, mở từ Spotlight/Dock/Applications không cần Terminal).
- Có file cài đặt độc lập để mang sang cài trên các máy Mac Apple Silicon khác mà không yêu cầu máy đích cài Rust/Node và chưa cần tài khoản Apple Developer trả phí.
- Khi đẩy phiên bản mới lên GitHub Releases, các máy đang chạy app sẽ tự phát hiện, hiển thị giao diện thông báo cập nhật và cho phép kéo bản mới về cài đè rồi tự khởi động lại.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **Đóng gói trọn bộ bằng 1 lệnh (`./scripts/package-macos.sh`):**
  - Tự build mới Mobile PWA (`web/dist/`) trước khi build `cargo build --release --bin agent-desk` cho Apple Silicon (`arm64`) để toàn bộ tài nguyên (SVG, SQLite `bundled`, PWA) nằm gọn trong 1 binary mới nhất.
  - Xuất ra thư mục `dist/` 4 đầu ra đồng bộ:
    1. `Agent Desk.app` — macOS app bundle chuẩn (`Info.plist`, `AppIcon.icns`, ký ad-hoc mặc định).
    2. `Agent-Desk-<version>-arm64.dmg` — file cài kéo-thả cho lần cài đầu (chứa `Agent Desk.app`, symlink `/Applications`, `README-First-Launch.txt`).
    3. `Agent-Desk-<version>-arm64.zip` — gói nén `ditto` chuẩn macOS phục vụ tự cập nhật nền không cần mount DMG.
    4. `latest.json` — manifest phiên bản mới nhất (`version`, `tag`, `arch`, `notes`, `downloadUrl`, `dmgUrl`, `sha256`, `sizeBytes`, `publishedAt`).
  - Hỗ trợ cờ `--install` để build và cài đè nhanh vào `/Applications/Agent Desk.app` trên máy dev cục bộ.
  - Hỗ trợ tùy chọn biến môi trường `CODESIGN_IDENTITY` và `NOTARYTOOL_PROFILE` để sau này khi có chứng chỉ Apple Developer chỉ cần truyền vào là ký & notarize được ngay.
- **Chạy mượt ngoài Terminal:** Khi mở từ Finder/Dock/Spotlight, app tự nạp `PATH` từ login shell của người dùng để toàn bộ 6 coding agent (`agy`, `cline`, `cursor-agent`, `devin`, `opencode`, `codex`), `git`, `ngrok` và MCP servers (`node`, `npx`, `uvx`) hoạt động giống hệt lúc chạy từ Terminal.
- **Tự cập nhật 1 chạm qua GitHub Releases:**
  - Đọc `https://github.com/<owner>/<repo>/releases/latest/download/latest.json` (redirect tĩnh, tránh giới hạn 60 req/giờ của GitHub REST API).
  - Hỗ trợ cấu hình `owner/repo` lúc build (`AGENT_DESK_UPDATE_REPO`) và chỉnh nóng trong `Settings → General` (lưu tại `state.db`).
  - Giao diện GPUI đồng bộ theme hiện tại (tiếng Anh): badge ở Sidebar footer, banner có thể ẩn tạm theo từng version, và mục **App Updates** trong `Settings → General` hiển thị changelog, nút kiểm tra, tiến độ tải và nút **Update & Restart**.
  - Xác minh toàn vẹn SHA-256, giải nén bằng `ditto`, kiểm tra cấu trúc bundle trước khi thoát app, đổi `.app` an toàn kèm backup rollback và tự khởi động lại.
  - Tự chuyển sang chế độ tải thủ công (**Download DMG**) khi đang chạy ở chế độ dev (`cargo run`) hoặc thư mục cài không có quyền ghi.

### Non-Goals
- Hỗ trợ máy Mac chip Intel (`x86_64`) / Universal binary (chỉ hỗ trợ Apple Silicon `arm64`).
- Ký Apple Developer ID trả phí & notarization bắt buộc ngay bây giờ (chỉ chừa sẵn đường cắm).
- Xác thực GitHub Private repo (PAT) cho luồng auto-update (ưu tiên GitHub Releases trên repo Public — có thể tách repo Public riêng chỉ đăng Releases nếu mã nguồn ở repo Private).
- Tự đẩy release lên GitHub từ script (script chỉ sinh file tại `dist/` và in sẵn lệnh `gh release create` tham khảo).
- Cài symlink CLI toàn cục `/usr/local/bin/agent-desk` (nút Cài/Gỡ Antigravity Hooks 1 chạm trong Settings đã trỏ thẳng vào `current_exe()`, và `build_hook_command` đã bọc ngoặc kép đường dẫn có khoảng trắng).
- UI cập nhật Desktop trên Mobile PWA (cập nhật ứng dụng chỉ thao tác trên Desktop GPUI).

### Anti-Goals
- Không kéo thêm công cụ đóng gói ngoài (`cargo-bundle`, `cargo-packager`, `create-dmg`), framework Objective-C (`Sparkle.framework`), hay crate Rust mới ngoài `[workspace.dependencies]`.
- Không làm chậm hoặc treo lúc mở app nếu `~/.zshrc` của người dùng có plugin chậm/hỏi tương tác hoặc máy đang ngoại tuyến.
- Không bao giờ để mất `Agent Desk.app` nếu bước tải, xác minh, giải nén hoặc hoán đổi gặp lỗi giữa chừng.
- Không bao giờ ghi đè nhầm `target/debug/agent-desk` hay xóa nhầm thư mục không phải `.app` bundle.

---

## 3. Ràng buộc kỹ thuật (Constraints)

- **Hệ điều hành & Kiến trúc:** macOS 13.0+ (`LSMinimumSystemVersion = 13.0`), Apple Silicon (`arm64`), GPUI `0.2.2`, Xcode đầy đủ cho shader `metal`.
- **Rust Edition 2024:** `std::env::set_var` là `unsafe` nên việc cập nhật `PATH` bắt buộc phải chạy trên **main thread trước khi gọi `Application::new()` hoặc tạo bất kỳ thread nào**.
- **Ranh giới crate (`AGENTS.md` §2):**
  - `crates/core`: không phụ thuộc `gpui`, `reqwest`, `tokio`, `axum`. Chỉ nối `sha2.workspace = true` (đã có sẵn trong `[workspace.dependencies]`).
  - `crates/server`: không phụ thuộc `gpui`; giữ toàn bộ phần `reqwest` + `tokio` tại `crates/server/src/update_bridge.rs`.
  - `crates/app`: tách state thuần (`crates/app/src/update_state.rs`) khỏi phần `Render` GPUI.
- **Ký ad-hoc & Gatekeeper (chưa có Apple Developer ID):**
  - Lần đầu cài từ `.dmg` tải qua mạng trên máy Mac khác, người dùng cần xác nhận mở 1 lần trong *System Settings → Privacy & Security → Open Anyway* (hoặc `xattr -dr com.apple.quarantine "/Applications/Agent Desk.app"`). Hướng dẫn ngắn này được đặt sẵn trong `.dmg` (`README-First-Launch.txt`).
  - Các lần tự cập nhật trong app về sau tải trực tiếp qua `reqwest` (không qua trình duyệt) nên không bị macOS gắn cờ quarantine, giúp khởi động lại sau update mượt hơn. Lưu ý đánh đổi chấp nhận được: các quyền TCC hệ thống đang dùng (`Microphone`, `Speech Recognition` của Voice 5D-2 và `Local Network`) có thể bị macOS hỏi cấp lại sau một bản update ký ad-hoc.
- **Bảo toàn dữ liệu người dùng:** Dữ liệu tại `~/.agent-desk/state.db` và `~/.agent-manager/hub.db` (read-only) độc lập hoàn toàn với `.app` bundle và được giữ nguyên qua mọi lần cài đặt/cập nhật.
- **Đồng nhất UI Desktop:** Toàn bộ nhãn/thông báo UI Desktop viết bằng tiếng Anh nhất quán với UI Parts 1–5, dùng 100% `ThemeTokens` và icon Lucide nhúng sẵn.

---

## 4. Các hướng tiếp cận đã cân nhắc (Approaches)

### 4.1. Đóng gói file cài đặt macOS

| Phương án | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 *(Đã chọn)*** — Script thuần công cụ macOS tạo `.app` + `.dmg` (+ `.zip`, `latest.json`) | Dùng `swift` CoreGraphics, `sips`, `iconutil`, `codesign`, `ditto`, `hdiutil` sẵn có trên macOS trong `scripts/package-macos.sh`, kèm cờ `--install` cục bộ. | 0 tool/crate ngoài, minh bạch dễ học, trải nghiệm kéo-thả chuẩn macOS, ít bị Gatekeeper chặn gắt khi chưa có Developer ID. Cửa sổ `.dmg` dùng bố cục Finder cơ bản, không tự cài symlink CLI toàn cục. |
| **Cách 2** — Trình cài đặt `.pkg` (`pkgbuild` + `productbuild`) | Gói wizard "Next → Install" có thể tự tạo symlink CLI `/usr/local/bin/agent-desk`. | Khi chưa có Developer ID, Gatekeeper cảnh báo `.pkg` nặng hơn `.dmg`, bắt nhập mật khẩu admin và gỡ cài rườm rà hơn kéo `.app` vào Thùng rác. |
| **Cách 3** — Công cụ Rust bên thứ ba (`cargo-packager`) | Cài `cargo-packager` + `Packager.toml` để sinh `.app`/`.dmg`. | Phải cài thêm tool biên dịch nặng ngoài repo và che khuất cơ chế macOS bundle; không cần thiết vì dự án chỉ nhắm macOS. |

**Lý do chọn Cách 1:** Đạt trải nghiệm cài tự nhiên nhất cho cả máy cục bộ lẫn máy Mac khác khi chưa có Apple Developer ID, giữ repo gọn nhẹ không phụ thuộc công cụ ngoài.

### 4.2. Cơ chế cập nhật phiên bản mới

| Phương án | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Hướng A *(Đã chọn)*** — Tự cập nhật 1 chạm thuần Rust qua GitHub Releases (`latest.json` + `.zip` + SHA-256) | Dùng `reqwest` và `sha2` sẵn có trong workspace, UI GPUI đồng bộ theme, tải `.zip` + kiểm tra SHA-256 + hoán đổi `.app` nguyên tử có rollback + tự khởi động lại. | 0 dependency mới, giao diện khớp hoàn toàn với app, 1 chạm là xong update, fallback mở `.dmg` khi ở dev/thiếu quyền ghi. Cần viết & test kỹ quy trình verify + swap có rollback. |
| **Hướng B** — Chỉ báo bản mới & mở link tải `.dmg` | App chỉ kiểm tra `latest.json`, hiện thông báo và mở trình duyệt tải `.dmg`. | Code đơn giản nhất, nhưng mỗi lần cập nhật người dùng phải tự mở `.dmg` kéo đè thủ công. |
| **Hướng C** — Nhúng Sparkle framework của macOS | Nhúng `Sparkle.framework` (Objective-C) vào `.app` và gọi qua FFI. | Có sẵn EdDSA, nhưng nặng, phải duy trì cầu nối Objective-C/FFI và UI cửa sổ Cocoa rời không khớp theme GPUI. |

**Lý do chọn Hướng A:** Đáp ứng trực tiếp luồng "hiện UI update rồi kéo bản mới về" mà vẫn thuần Rust/GPUI, không kéo thêm thư viện ngoài.

---

## 5. Thiết kế chi tiết

### 5.1. Phần 1A — Cấu trúc đóng gói macOS (`packaging/macos/` & `scripts/package-macos.sh`)

#### Các tệp mới & đồng bộ nguồn duy nhất cho `Info.plist`
- **Nguồn duy nhất cho `Info.plist` (`crates/app/assets/Info.plist` + `crates/app/build.rs`) *(quyết định kỹ thuật để giữ tương thích Voice 5D-2)*:**
  - Giữ nguyên `CFBundleIdentifier` hiện hành của repo là **`com.agentdesk.desktop`** (đã dùng trong `crates/app/assets/Info.plist` và `crates/core/src/voice/macos_stt.m`) để không làm đứt danh tính LaunchServices và quyền TCC hiện có.
  - Bổ sung đầy đủ các khóa bundle vào `crates/app/assets/Info.plist` (dùng làm nguồn chuẩn chung thay vì tách hai file `Info.plist` dễ lệch nhau):
    - `CFBundleIdentifier`: `com.agentdesk.desktop`
    - `CFBundleName` / `CFBundleDisplayName`: `Agent Desk`
    - `CFBundleExecutable`: `agent-desk`
    - `CFBundleIconFile`: `AppIcon`
    - `CFBundlePackageType`: `APPL`
    - `CFBundleInfoDictionaryVersion`: `6.0`
    - `LSMinimumSystemVersion`: `13.0`
    - `NSHighResolutionCapable`: `true`
    - `LSApplicationCategoryType`: `public.app-category.developer-tools`
    - Giữ nguyên `NSMicrophoneUsageDescription` và `NSSpeechRecognitionUsageDescription` (bắt buộc cho Voice/STT 5D-2, tránh `SIGABRT` trong bản `.app`).
    - Bổ sung `NSLocalNetworkUsageDescription`: `"Agent Desk runs a local server so your phone and local tools can connect on your network."`
  - Cập nhật `crates/app/build.rs`:
    - Khai báo `cargo:rerun-if-env-changed=AGENT_DESK_BUNDLE_BUILD`.
    - Khi chạy dev bình thường (`cargo run --bin agent-desk`, không đặt `AGENT_DESK_BUNDLE_BUILD=1`): đọc `crates/app/assets/Info.plist`, đồng bộ `CFBundleShortVersionString` theo `CARGO_PKG_VERSION`, ghi ra `OUT_DIR/Info.plist` và tiếp tục link `-Wl,-sectcreate,__TEXT,__info_plist,<OUT_DIR>/Info.plist` để `cargo run` dùng Voice/STT bình thường.
    - Khi đóng gói `.app` (`AGENT_DESK_BUNDLE_BUILD=1` do `scripts/package-macos.sh` đặt): **bỏ qua** `-sectcreate,__TEXT,__info_plist` để binary Mach-O bên trong `Agent Desk.app` không mang thêm một bản plist nhúng trùng lặp/lệch version; macOS sẽ đọc trực tiếp `Agent Desk.app/Contents/Info.plist` được sinh từ đúng file `crates/app/assets/Info.plist` và đồng bộ `CFBundleShortVersionString` / `CFBundleVersion` theo `Cargo.toml` (hỗ trợ ghi đè `CFBundleVersion` qua biến `BUILD_NUMBER` nếu cần).
- `packaging/macos/entitlements.plist` *(quyết định kỹ thuật cho Hardened Runtime)*: chứa ít nhất `com.apple.security.device.audio-input = true` để khi sau này ký bằng `CODESIGN_IDENTITY` kèm `--options runtime` thì `AVAudioEngine` (Voice/STT) vẫn hoạt động không bị chặn.
- `packaging/macos/render_icon.swift`: script nhỏ dùng `CoreGraphics` + `ImageIO` có sẵn trên macOS để vẽ chính xác logo biểu tượng `>_` + chấm vàng cam từ `web/public/favicon.svg` ra ảnh PNG 1024×1024 trong suốt ở 4 góc *(tránh `web/public/icon-512.png` hiện chỉ là ô nền trơn và tránh lỗi `qlmanage` trong môi trường không có WindowServer/sandbox)*. Sau đó `sips` tạo đủ 10 kích thước chuẩn trong `AppIcon.iconset` (`16x16` đến `512x512@2x`) và `iconutil -c icns` nén thành `AppIcon.icns`.
- `packaging/macos/README-First-Launch.txt`: hướng dẫn song ngữ ngắn (tiếng Việt + tiếng Anh) đặt ngay trong ổ `.dmg`, ghi rõ cách kéo `Agent Desk.app` vào `Applications` và thao tác mở lần đầu qua *Privacy & Security → Open Anyway* (hoặc lệnh `xattr -dr com.apple.quarantine "/Applications/Agent Desk.app"`).
- `scripts/package-macos.sh` (`chmod +x`, `set -euo pipefail`):
  - **Cờ hỗ trợ:**
    - `--install`: cài đè `dist/Agent Desk.app` vào `/Applications/Agent Desk.app` sau khi đóng gói (kiểm tra trước xem tiến trình đang chạy từ `/Applications/Agent Desk.app` hay không để cảnh báo/dừng an toàn trước khi thay thế).
    - `--skip-web`: bỏ qua `npm run build` trong `web/` (tiện khi lặp nhanh ở máy dev; vẫn báo lỗi nếu thiếu `web/dist/index.html`).
    - `--repo <owner/repo>`: gắn repo GitHub Releases mặc định vào binary qua `AGENT_DESK_UPDATE_REPO` lúc biên dịch và sinh URL thật trong `latest.json` (cũng nhận từ biến môi trường `AGENT_DESK_UPDATE_REPO`).
    - `--notes <text>` / `--notes-file <path>`: nội dung ghi chú phát hành đưa vào `latest.json` (mặc định `"Agent Desk v<version> for macOS Apple Silicon."`).
    - `--out-dir <path>`: thư mục xuất file (mặc định `<repo>/dist`).
  - **Trình tự thực thi:**
    1. Đọc `version` từ `[workspace.package]` của `Cargo.toml` gốc; xác nhận kiến trúc `arm64`.
    2. Tự phát hiện `DEVELOPER_DIR` tạm cho lệnh `cargo` nếu `xcode-select -p` đang trỏ `CommandLineTools` mà `/Applications/Xcode.app/Contents/Developer` tồn tại *(không ghi cứng vào `.cargo/config.toml`)*.
    3. Chạy `(cd web && npm run build)` (trừ khi truyền `--skip-web`) và xác nhận `web/dist/index.html` tồn tại.
    4. Chạy `AGENT_DESK_BUNDLE_BUILD=1 cargo build --release --bin agent-desk` (truyền thêm `AGENT_DESK_UPDATE_REPO` nếu có).
    5. Sinh `AppIcon.icns` vào thư mục tạm.
    6. Dựng `dist/Agent Desk.app/Contents/{MacOS/agent-desk, Resources/AppIcon.icns, Info.plist}` (trong đó `Contents/Info.plist` được tạo từ `crates/app/assets/Info.plist` và cập nhật `CFBundleShortVersionString`/`CFBundleVersion` qua `/usr/libexec/PlistBuddy`).
    7. Ký bundle:
       - Mặc định: `codesign --force --deep --sign - "dist/Agent Desk.app"`.
       - Nếu có `CODESIGN_IDENTITY`: `codesign --force --deep --options runtime --entitlements packaging/macos/entitlements.plist --timestamp --sign "$CODESIGN_IDENTITY" "dist/Agent Desk.app"`.
       - Xác minh bằng `codesign --verify --deep --strict`.
    8. Tạo `dist/Agent-Desk-<version>-arm64.zip` bằng `ditto -c -k --sequesterRsrc --keepParent`; tính `sha256` (`shasum -a 256`) và `sizeBytes` (`stat -f%z`).
    9. Tạo `dist/Agent-Desk-<version>-arm64.dmg` bằng `hdiutil create -volname "Agent Desk <version>" -srcfolder <staging> -ov -format UDZO` (gồm `Agent Desk.app`, symlink `Applications -> /Applications`, và `README-First-Launch.txt`).
    10. Nếu đặt đủ `CODESIGN_IDENTITY` và `NOTARYTOOL_PROFILE`: gọi `xcrun notarytool submit ... --wait` và `xcrun stapler staple` cho `.dmg` (cùng submit `.zip`).
    11. Sinh `dist/latest.json` (trường hợp chưa truyền `--repo` thì in cảnh báo rõ ràng và điền placeholder `OWNER/REPO` để người dùng biết cần cấu hình repo trước khi đăng).
    12. Nếu có `--install`, thay thế nguyên tử `/Applications/Agent Desk.app`.
    13. In bảng tóm tắt đường dẫn các file xuất ra, mã SHA-256 và lệnh mẫu `gh release create v<version> ...`.
- Cập nhật `.gitignore`: thêm `/dist` để không bao giờ commit nhầm sản phẩm đóng gói.

---

### 5.2. Phần 1B — Nạp `PATH` Login Shell khi chạy GUI ngoài Terminal

- **Vị trí:** `crates/core/src/shell_env.rs` (logic thuần + probe có timeout) và gọi từ `crates/app/src/main.rs`.
- **Điều kiện chạy (`should_hydrate_shell_path`):**
  - Bỏ qua nếu `AGENT_DESK_SKIP_SHELL_ENV` là `1` hoặc `true`.
  - Bỏ qua nếu `std::io::stdin().is_terminal()` là `true` **và** `PATH` hiện tại đã có ít nhất một thư mục ngoài tập mặc định của Apple (`/usr/bin`, `/bin`, `/usr/sbin`, `/sbin`) → giữ thời gian khởi động khi dev qua `cargo run` bằng 0.
  - Chạy khi mở từ Finder/Dock/Spotlight/`open -a` (stdin không phải TTY hoặc `PATH` tối giản).
- **Cơ chế probe an toàn (`probe_login_shell_path`):**
  - Đọc `$SHELL` (mặc định `/bin/zsh`). Hỗ trợ cú pháp in marker riêng cho `zsh`/`bash`/`sh`/`ksh` (`"$PATH"`) và `fish` (`(string join ':' $PATH)`); shell lạ fallback về `/bin/zsh`.
  - Chạy `<shell> -l -i -c 'printf "__AGENT_DESK_PATH_START__%s__AGENT_DESK_PATH_END__" ...'` với `stdin(Stdio::null())`, `stderr(Stdio::null())`, tách process group (`process_group(0)`), timeout cứng **2.5 giây**.
  - Nếu quá timeout: `killpg(pid, SIGKILL)` toàn bộ nhóm tiến trình con để không bao giờ treo khởi động hay để lại shell mồ côi.
  - Bóc tách đúng đoạn nằm giữa cặp marker cuối cùng (`extract_marked_path`) nên bỏ qua mọi banner/MOTD từ `.zshrc`.
- **Ghép fallback (`merge_path_entries`):**
  - Luôn ghép theo thứ tự ưu tiên (khử trùng lặp, giữ nguyên thứ tự): `probed` → `PATH hiện tại` → các thư mục phổ biến trên macOS nếu thực sự tồn tại trên đĩa (`~/.local/bin`, `~/.cargo/bin`, `~/.volta/bin`, `~/.bun/bin`, `~/.npm-global/bin`, `/opt/homebrew/bin`, `/opt/homebrew/sbin`, `/usr/local/bin`, `/usr/local/sbin`).
- **Tích hợp an toàn với Rust Edition 2024 (`crates/app/src/main.rs`):**
  - Gọi ngay đầu `run_gui_app()`, **trước `Application::new()` và trước mọi lệnh spawn thread**.
  - Ghi rõ comment `// SAFETY:` trên lời gọi `unsafe { std::env::set_var("PATH", merged) }` để khẳng định tiến trình đang đơn luồng tuyệt đối.

---

### 5.3. Phần 2A — Lõi Updater thuần trong `crates/core/src/updater.rs`

#### Cấu hình lưu bền (`UpdateSettings`)
- Lưu trong `state.db` (`SettingsStore`, bucket `setting`, key `"app_update_settings_v1"`):
  ```json
  {
    "repo": "owner/repo",
    "autoCheck": true,
    "dismissedVersion": null
  }
  ```
- Độ ưu tiên xác định repo: `settings.repo` (nếu không rỗng) → giá trị biên dịch `option_env!("AGENT_DESK_UPDATE_REPO")` → chưa cấu hình (`Unconfigured`).
- Kiểm tra định dạng `owner/repo`: đúng 1 dấu `/`, cả hai vế không rỗng, chỉ chứa `[A-Za-z0-9._-]`, cấm `.` / `..`.
- URL kiểm tra cố định: `https://github.com/{repo}/releases/latest/download/latest.json`.

#### Schema manifest (`latest.json` — `UpdateManifest`)
```json
{
  "schema": 1,
  "version": "0.2.0",
  "tag": "v0.2.0",
  "arch": "arm64",
  "publishedAt": "2026-12-22T10:00:00Z",
  "notes": "Short release notes...",
  "downloadUrl": "https://github.com/owner/repo/releases/download/v0.2.0/Agent-Desk-0.2.0-arm64.zip",
  "dmgUrl": "https://github.com/owner/repo/releases/download/v0.2.0/Agent-Desk-0.2.0-arm64.dmg",
  "sha256": "<64-hex-chars>",
  "sizeBytes": 28412990
}
```
- Validate nghiêm ngặt:
  - `schema == 1` (từ chối schema tương lai chưa hỗ trợ).
  - `arch == "arm64"` (chỉ chấp nhận gói khớp kiến trúc Apple Silicon).
  - `version` parse hợp lệ theo `SemVer` (`major.minor.patch` + prerelease tùy chọn, bỏ tiền tố `v` nếu có).
  - `downloadUrl` bắt buộc là `https://` (chỉ cho `http://127.0.0.1` / `http://localhost` trong `#[cfg(test)]`), không chứa khoảng trắng/ký tự điều khiển; `dmgUrl` nếu có cũng áp dụng quy tắc tương tự.
  - `sha256` đúng 64 ký tự hex hợp lệ.
  - `notes` giới hạn hiển thị tối đa (ví dụ 8 KiB) để tránh payload quá lớn.

#### Trait transport (`UpdateHttpTransport`)
- Đặt tại `crates/core/src/updater.rs` (tương tự `GitForgeHttpTransport`):
  - `fetch_text(&self, url: &str, timeout: Duration, max_bytes: usize) -> Result<String, UpdateError>`
  - `download_to_file(&self, url: &str, dest: &Path, timeout: Duration, max_bytes: u64, on_progress: &dyn Fn(u64, Option<u64>)) -> Result<u64, UpdateError>`
- Cung cấp thêm `UnavailableUpdateTransport` cho môi trường test không mạng.

#### Phát hiện khả năng tự cập nhật (`detect_install_capability`)
- Dựa vào `std::env::current_exe()` (có canonicalize):
  - Nếu khớp mẫu `<parent>/<Name>.app/Contents/MacOS/<exe>` **và** `<parent>` có quyền ghi thực tế (kiểm chứng bằng tạo & xóa file probe tạm trong `<parent>`): trả về `InstallCapability::SelfUpdate { app_bundle_path }`.
  - Nếu không nằm trong `.app` bundle (ví dụ `target/debug/agent-desk`): trả về `InstallCapability::ManualDownloadOnly { reason: NotRunningFromAppBundle }`.
  - Nếu thư mục cha của `.app` không có quyền ghi (ví dụ tài khoản macOS non-admin với `/Applications`): trả về `InstallCapability::ManualDownloadOnly { reason: BundleDirectoryNotWritable { dir } }`.

#### Quy trình tải, xác minh & hoán đổi nguyên tử
1. **Dọn dẹp staging cũ:** Xóa các thư mục staging cũ trong `~/.agent-desk/updates/` trước khi bắt đầu tải bản mới.
2. **Tải về vùng staging:** Tải `.zip` vào `~/.agent-desk/updates/staging-<version>-<pid>/update.zip` (giới hạn tối đa `512 MiB`, timeout 5 phút), báo tiến độ về UI qua callback.
3. **Xác minh SHA-256:** Đọc file dạng stream bằng `sha2::Sha256` (đã có trong workspace), so sánh với `manifest.sha256`; sai lệch → xóa file staging và trả lỗi `ChecksumMismatch`.
4. **Giải nén & kiểm tra bundle:**
   - Giải nén bằng `/usr/bin/ditto -x -k update.zip extracted/` (giữ nguyên quyền thực thi, symlink, chữ ký ad-hoc).
   - Tìm đúng 1 bundle `*.app` trong `extracted/` (ưu tiên `Agent Desk.app`), xác minh `<staged_app>/Contents/Info.plist` là file thật và `<staged_app>/Contents/MacOS/agent-desk` tồn tại, là file thường có bit executable (từ chối symlink trỏ ra ngoài thư mục staging).
5. **Hoán đổi an toàn & tự khởi động lại (`spawn_apply_and_relaunch_helper`):**
   - Ghi script `~/.agent-desk/updates/apply-<pid>.sh` (quyền `0o700`, toàn bộ đường dẫn được single-quote an toàn cho dấu cách trong `Agent Desk.app`) và chạy tách nền (`process_group(0)`, log vào `~/.agent-desk/updates/last-update.log`).
   - Trình tự script:
     1. Chờ tối đa 20 giây (mỗi 0.2s kiểm tra `kill -0 "$OLD_PID"`) để tiến trình cũ thoát sạch sau `cx.quit()`. Nếu sau 20s vẫn chưa thoát → dừng an toàn, không chạm vào `.app` hiện tại.
     2. Xóa backup cũ `$TARGET.update-backup` nếu tồn tại.
     3. Đổi tên bản hiện tại sang `$BACKUP` (`mv "$TARGET" "$BACKUP"`).
     4. Chuyển bản mới vào `$TARGET` (`mv "$STAGED_APP" "$TARGET"`, fallback `ditto "$STAGED_APP" "$TARGET"` nếu khác volume).
     5. Nếu bước 4 thất bại → lập tức hoàn tác `mv "$BACKUP" "$TARGET"`, ghi log lỗi và thoát mã lỗi.
     6. Thành công → xóa `$BACKUP`, xóa thư mục staging và tự xóa script tạm; chạy `/usr/bin/open "$TARGET"` để mở lại bản mới.
   - Ngay sau khi spawn helper thành công, `crates/app` gọi `cx.quit()` để đóng sạch HTTP/WS server, Keep-Awake và ACP agents.

---

### 5.4. Phần 2B — Transport Bridge trong `crates/server/src/update_bridge.rs`

- `ReqwestUpdateTransport` dùng `reqwest` (TLS `rustls-tls`) và 1-worker `tokio::runtime::Runtime` riêng giống `ReqwestGitForgeTransport`.
- **Chính sách Redirect đặc thù cho GitHub Releases:**
  - Cho phép redirect tối đa 10 bước sang domain khác (bắt buộc vì `github.com` redirect sang `objects.githubusercontent.com`).
  - **Cấm tuyệt đối hạ cấp HTTPS → HTTP** trong chuỗi redirect (nếu URL đích không phải `https://`, chặn ngay — trừ test localhost).
  - Không gửi header xác thực nhạy cảm; chỉ gắn `User-Agent: Agent-Desk/<version>`.
- Đọc manifest giới hạn `256 KiB` (`fetch_text`).
- Tải file kiểu streaming (`resp.chunk().await`), ghi thẳng xuống đĩa, enforce `max_bytes`, và throttle callback tiến độ (mỗi ~64 KiB hoặc 100ms) để không làm ngập kênh cập nhật UI.

---

### 5.5. Phần 2C — State thuần & Giao diện GPUI (`crates/app`)

#### Pure State (`crates/app/src/update_state.rs`)
- Struct thuần `AppUpdateState` (unit test 100% không cần GPU):
  - `current_version: String` (`env!("CARGO_PKG_VERSION")`)
  - `settings: UpdateSettings`
  - `compile_time_repo: Option<String>` (`option_env!("AGENT_DESK_UPDATE_REPO")`)
  - `install_capability: InstallCapability`
  - `status: UpdateUiStatus`: `Idle`, `Checking`, `UpToDate { checked_at_ms }`, `Available(UpdateReleaseInfo)`, `Downloading { release, downloaded_bytes, total_bytes }`, `Verifying { release }`, `Applying { version }`, `Failed { message, release }`.
- Các hàm thuần hỗ trợ UI: `effective_repo()`, `should_show_sidebar_badge()`, `should_show_update_banner()`, `download_progress_fraction()`, `format_progress_label()`.

#### Vòng đời kiểm tra tự động
- Sau khi cửa sổ GPUI mở lên khoảng 3 giây, nếu `settings.auto_check == true` và `effective_repo()` khác `None`, chạy 1 lượt kiểm tra nền trên worker thread.
- Lỗi mạng/timeout ở lượt kiểm tra nền tự động **không** hiện cảnh báo làm phiền (giữ `Idle` / log stderr); chỉ lượt bấm tay **Check for Updates** mới hiển thị thông báo lỗi cụ thể trên UI.

#### Điểm hiển thị trên giao diện Desktop (tiếng Anh, 100% `ThemeTokens`)
1. **Sidebar footer (`crates/app/src/sidebar_view.rs`):** Khi có bản mới (`Available` / `Downloading` / `Verifying`), hiện nút icon `IconName::Download` có chấm nhấn nhỏ cạnh nút Shortcuts/Theme; bấm vào mở thẳng `Settings → General`.
2. **Update Banner (thanh gọn có thể ẩn tạm):** Khi `should_show_update_banner()` đúng (có bản mới và khác `settings.dismissed_version`), hiện thanh thông báo mỏng phía trên vùng chat/workspace: `"Agent Desk vX.Y.Z is available"`, nút chính **`Update & Restart`** (hoặc **`Download DMG`** khi `ManualDownloadOnly`), nút **`Details`** mở `Settings → General`, và nút **`×`** lưu `dismissed_version` vào `state.db`.
3. **Thẻ "App Updates" trong `Settings → General` (`crates/app/src/remote_access_view.rs`):**
   - Hiển thị phiên bản hiện tại (`v0.1.0`) và chế độ cài (`Installed App` hoặc `Manual Download Only` kèm lý do gọn).
   - Bật/tắt **Automatically check for updates on launch**.
   - Ô nhập + nút Save cho **GitHub Releases Repository** (`owner/repo`, ví dụ `username/agent-desk-releases`), hiển thị gợi ý nếu đang dùng mặc định lúc build.
   - Nút **Check for Updates** (`IconName::RefreshCw`) và trạng thái hiện tại.
   - Khi có bản mới / đang tải: khung hiển thị release notes, thanh tiến độ (`Downloading 14.2 / 28.5 MB (50%)` → `Verifying & extracting…` → `Restarting…`), nút chính **`Update & Restart`** (chế độ `SelfUpdate`) hoặc **`Open Download`** (mở `dmgUrl` qua `/usr/bin/open` ở chế độ `ManualDownloadOnly`), cùng liên kết phụ **`Download DMG`**.

---

## 6. Phần để ngỏ cho người triển khai (Left to the Builder)

- Khoảng cách lề, padding và bố cục chi tiết của thẻ **App Updates** trong `Settings → General` và Update Banner (miễn đồng bộ hệ `ThemeTokens` và `ui_kit` hiện có).
- Tỉ lệ bo góc/padding chuẩn Apple HIG bên trong `packaging/macos/render_icon.swift` dựa trên hình học của `web/public/favicon.svg`.
- Quy ước đặt tên file tạm nội bộ trong `~/.agent-desk/updates/` và chi tiết cơ chế kênh giao tiếp nền (mpsc/async task GPUI) cập nhật tiến độ tải lên `AgentDeskView`.
- Cấu trúc chi tiết các test fixture và mock transport cho bộ unit test.

---

## 7. Chiến lược kiểm thử & Xác minh

- **Unit tests `crates/core`:**
  - `shell_env`: `should_hydrate_shell_path`, `shell_probe_command` (`zsh`/`bash`/`fish`/unknown), `extract_marked_path` có văn bản nhiễu trước/sau marker, `merge_path_entries` (ưu tiên + khử trùng lặp), kiểm thử timeout + kill process group.
  - `updater`: `SemVer` (so sánh chuẩn, tiền tố `v`, prerelease, chuỗi hỏng), `build_latest_manifest_url` (hợp lệ & chặn ký tự độc/path traversal), `UpdateManifest` validation (schema, arch, HTTPS-only, SHA-256 hex), xác minh SHA-256 đúng & sai, `detect_install_capability` (trong `.app` ghi được / không ghi được / dev binary), luồng tải + giải nén + kiểm tra bundle với mock `UpdateHttpTransport`, sinh script hoán đổi an toàn cho đường dẫn có dấu cách (`Agent Desk.app`).
  - `settings_store`: round-trip đọc/ghi `UpdateSettings` trong `state.db` và xử lý JSON hỏng.
- **Unit tests `crates/server`:**
  - `ReqwestUpdateTransport`: cho phép redirect HTTPS khác origin, chặn hạ cấp HTTPS→HTTP, giới hạn `max_bytes`, callback tiến độ tải (dùng mock TCP server có timeout đúng quy chuẩn `AGENTS.md` §4).
- **Unit tests `crates/app`:**
  - `update_state`: toàn bộ chuyển trạng thái `UpdateUiStatus`, `effective_repo`, `should_show_sidebar_badge`, `should_show_update_banner` (gồm logic `dismissed_version`), `format_progress_label`.
- **Kiểm chứng thực tế cuối chặng:**
  - Chạy đủ 4 cổng bắt buộc (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`).
  - Chạy `./scripts/package-macos.sh` kiểm chứng thực tế: `Agent Desk.app` vượt qua `codesign --verify --deep --strict`, `Info.plist` khớp version, `AppIcon.icns` hợp lệ, `.dmg` mount được với `Applications` symlink + `README-First-Launch.txt`, `.zip` khớp SHA-256 và `sizeBytes` trong `latest.json`.
