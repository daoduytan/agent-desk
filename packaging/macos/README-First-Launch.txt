Agent Desk for macOS (Apple Silicon)
======================================

[English]
1. Install: Drag "Agent Desk.app" onto the "Applications" folder shortcut.
2. First launch: Because this build is not notarized with an Apple Developer ID,
   macOS Gatekeeper may block the first launch from a downloaded DMG.
   - Option A: Try opening "Agent Desk" from Applications, click "Done", then open
     System Settings -> Privacy & Security -> scroll to Security and click "Open Anyway".
   - Option B: Run this command in Terminal:
       xattr -dr com.apple.quarantine "/Applications/Agent Desk.app"

[Tiếng Việt]
1. Cài đặt: Kéo "Agent Desk.app" thả vào lối tắt thư mục "Applications".
2. Mở lần đầu: Do bản cài chưa ký Apple Developer ID trả phí, macOS Gatekeeper có thể
   chặn ở lần mở đầu tiên khi tải qua mạng.
   - Cách 1: Thử mở "Agent Desk" trong Applications, bấm "Done", sau đó vào
     System Settings -> Privacy & Security -> kéo xuống mục Security và bấm "Open Anyway".
   - Cách 2: Chạy lệnh sau trong Terminal:
       xattr -dr com.apple.quarantine "/Applications/Agent Desk.app"
