# 樹莓派部署與維護 Runbook（Ubuntu Server 24.04 + systemd）

本文件為經過實機演練驗證之標準作業手冊（實測環境：**Raspberry Pi 5 4GB / Ubuntu Server 24.04 LTS ARM64**），採用全域 npm 套件 **`reink-weather`** 搭配 **`systemd`** 非 `root` 帳號常駐運作，無需額外架設 Nginx，即可在區網（或透過 Tailscale）提供 MUI 管理後台、手機預覽圖，並透過 Wi-Fi SSH 同步 Kindle / Kobo Standalone 行程。

> 本手冊分為兩部分：
> - **[Part A：第一次部署（First-Time Deployment）](#part-a第一次部署first-time-deployment)**
> - **[Part B：更新與日常維護（Upgrade & Maintenance）](#part-b更新與日常維護upgrade--maintenance)**

---

## 架構與路徑總覽

| 項目 | 建議值／預設路徑 | 說明 |
| --- | --- | --- |
| **安裝方式** | `npm install -g reink-weather` | 內建 API、MUI 後台與預編譯 ARMv7 Standalone 執行檔，免 clone／免 Rust |
| **執行檔路徑** | `/usr/bin/reink-weather` | 透過 NodeSource 安裝系統級 Node.js 24，避免 `nvm` 在 `systemd` 下的 PATH 問題 |
| **服務執行帳號** | `<user>`（非 `root` 一般帳號） | 例如燒錄映像檔時自訂的登入帳號；符合最小權限且與 `~/.ssh` 保持一致 |
| **持久化資料目錄** | `/home/<user>/.reink-weather/` | 集中存放 `.env` 與 `weather.sqlite`（WAL 模式），升級套件不遺失資料 |
| **電子紙 SSH 金鑰** | `/home/<user>/.ssh/id_eink` | 樹莓派專用免密碼金鑰（與開發機金鑰分離） |
| **服務監聽位址** | `http://0.0.0.0:3000` | 單一行程同時提供 `/api/*` 與後台靜態檔，個人區網／Tailscale 無需再跑 Nginx |
| **systemd 服務檔** | `/etc/systemd/system/reink-weather.service` | 開機自動啟動、異常自動重啟、支援 `SIGTERM` 優雅關閉 SQLite |

> **變數說明**：下文指令中出現的 `<user>`、`<pi-ip>`、`<kindle-ip>` 請替換為你實際的樹莓派登入帳號（如 `ubuntu` 或自訂名稱）、樹莓派區網 IP 與電子紙固定區網 IP。

---

## Part A：第一次部署（First-Time Deployment）

### Step 1：樹莓派基礎環境（Node.js 24 + 中文字型 + 時區）

登入樹莓派後執行：

```bash
# 1. 更新套件並安裝基礎工具與中文字型（供伺服器渲染電子紙／手機預覽 PNG 使用）
sudo apt-get update
sudo apt-get install -y ca-certificates curl fonts-noto-cjk

# 2. 設定台灣時區（確保 smart_day 21:00 切換與行程時間判斷正確）
sudo timedatectl set-timezone Asia/Taipei

# 3. 透過 NodeSource 安裝系統級 Node.js 24（固定安裝於 /usr/bin/node）
curl -fsSL https://deb.nodesource.com/setup_24.x | sudo -E bash -
sudo apt-get install -y nodejs

# 4. 確認架構、記憶體、時區與 Node 版本
uname -m && free -h && timedatectl | grep "Time zone"
node -v && npm -v
```

**檢核點**：
- `uname -m` 為 `aarch64`
- `Time zone` 為 `Asia/Taipei`
- `node -v` 為 `v24.x.x`

---

### Step 2：全域安裝 `reink-weather` 與建立 `.env`

```bash
# 1. 全域安裝 reink-weather（@resvg/resvg-js 會自動安裝對應 Linux ARM64 binary）
sudo npm install -g reink-weather

# 2. 確認執行檔路徑（預期為 /usr/bin/reink-weather）與 CLI 正常
which reink-weather
reink-weather --help
```

接著在**預計跑服務的非 `root` 帳號（`<user>`）**下建立持久化資料目錄與 `.env`：

```bash
mkdir -p ~/.reink-weather
chmod 700 ~/.reink-weather

cat > ~/.reink-weather/.env << 'EOF'
# 台灣中央氣象署 CWA Open Data 授權碼（選填；留空時自動使用免金鑰 Open-Meteo）
CWA_API_KEY=
HOST=0.0.0.0
PORT=3000
EOF
chmod 600 ~/.reink-weather/.env
```

> **選用：遷移開發機既有的地區與行程資料庫**  
> 若想保留原本開發機（如 Mac）上已建好的預設地區、行程與裝置清單：先停止開發機的 `reink-weather`（確保 SQLite WAL 已合併），再將開發機的 `weather.sqlite` 透過 `scp` 複製至樹莓派 `/home/<user>/.reink-weather/weather.sqlite`。

---

### Step 3：前景試跑與區網／手機預覽驗證

以 `<user>` 身分前景啟動一次：

```bash
reink-weather
```

**檢核點**：
1. 終端機日誌顯示：
   - 資料目錄：`/home/<user>/.reink-weather`
   - SQLite：`/home/<user>/.reink-weather/weather.sqlite`
   - 氣象來源：`CWA + Open-Meteo`（或免金鑰 `Open-Meteo`）
   - Standalone ARMv7 執行檔：`已內建就緒`
2. 以手機或電腦瀏覽器開啟並驗證：
   - 健康檢查：`http://<pi-ip>:3000/api/health`
   - MUI 管理後台：`http://<pi-ip>:3000`
   - 預覽圖：`http://<pi-ip>:3000/api/render/eink.png?preview=1`（確認繁體中文字型顯示清晰、無缺字方塊）
3. 驗證無誤後按 `Ctrl+C` 結束前景測試。

---

### Step 4：設定 `systemd` 常駐與開機自啟

> **為何使用非 `root` 帳號跑 `systemd`？**  
> `reink-weather` 監聽非特權埠 `3000`，完全不需要 `root` 權限。以 `<user>` 執行可落實最小權限隔離，並讓服務讀取的 `~/.reink-weather` 與 `~/.ssh/config` 和你平常登入測試的環境完全一致。  
> *(註：若前面步驟曾以 `root` 試跑過，請先移交資料目錄：`sudo mv /root/.reink-weather /home/<user>/.reink-weather && sudo chown -R <user>:<user> /home/<user>/.reink-weather`)*

建立 `/etc/systemd/system/reink-weather.service`（將 `<user>` 替換為實際使用者名稱）：

```bash
sudo tee /etc/systemd/system/reink-weather.service > /dev/null << 'EOF'
[Unit]
Description=reink-weather E-Ink Weather Dashboard Server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=<user>
Group=<user>
WorkingDirectory=/home/<user>
Environment=HOME=/home/<user>
Environment=NODE_ENV=production
ExecStart=/usr/bin/reink-weather --data-dir /home/<user>/.reink-weather
Restart=on-failure
RestartSec=5
TimeoutStopSec=15

[Install]
WantedBy=multi-user.target
EOF
```

啟用開機自啟並啟動服務：

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now reink-weather

# 檢查服務狀態、日誌與健康端點
sudo systemctl status reink-weather --no-pager
journalctl -u reink-weather -n 30 --no-pager
curl -s http://127.0.0.1:3000/api/health
```

**檢核點**：建議實際執行一次 `sudo reboot`，待重開機完成後以手機重新開啟 `http://<pi-ip>:3000`，確認服務確實開機自啟。

---

### Step 5：串接 Kindle / Kobo Wi-Fi SSH 與行程同步演練

若需要從樹莓派後台透過 Wi-Fi SSH 同步 Standalone 行程或推圖控制裝置，請依序完成以下設定。

#### 5.1 前置作業
1. **路由器綁定固定 IP**：在路由器為 Kindle / Kobo 的 MAC 位址設定 DHCP Reservation（靜態內網 IP `<kindle-ip>`），避免每次休眠醒來 IP 變動。
2. **喚醒裝置**：若電子紙正在 Standalone 純電池深度休眠中，**就近插上任意手機充電頭／電源**即可（約 10 秒自動喚醒並連回 Wi-Fi，無需接線至樹莓派）。
3. **確認裝置 `authorized_keys` 實際路徑**（自已可連線的開發機查詢）：
   ```bash
   ssh kindle 'ps | grep -iE "ssh|dropbear"; find /mnt/us /var/local /etc /root -name "authorized_keys" 2>/dev/null'
   ```
   - **Kindle（`jobman` Dropbear）**：`/mnt/us/jobman/ssh/etc/dropbear/authorized_keys`
   - **Kindle（傳統 USBNetwork）**：`/mnt/us/usbnet/etc/authorized_keys`
   - **Kobo（原生 OpenSSH）**：`/.ssh/authorized_keys`（另須確認 `/etc/ssh/initial_ssh_setup.sh` 已補上 `$SSH_ORIGINAL_COMMAND` 轉發，見 [電子紙裝置指南](./eink-devices.md#ssh-連線與主機設定kindle--kobo)）

#### 5.2 在樹莓派（`<user>`）產生電子紙專用免密碼金鑰

```bash
ssh-keygen -t ed25519 -f ~/.ssh/id_eink -N "" -C "<user>@rpi-eink"
# （僅當舊版 Dropbear 不支援 ed25519 時，改用：ssh-keygen -t rsa -b 4096 -f ~/.ssh/id_eink -N ""）
```

#### 5.3 將樹莓派公鑰「追加」至電子紙（保留開發機原公鑰）

由已具備 SSH 存取權限的開發機以管線安全追加（先補換行避免黏行，請將路徑換成步驟 5.1 查到的實際路徑）：

```bash
ssh <rpi-alias> 'cat ~/.ssh/id_eink.pub' | ssh kindle 'sh -c "printf \"\n\" >> /mnt/us/jobman/ssh/etc/dropbear/authorized_keys && cat >> /mnt/us/jobman/ssh/etc/dropbear/authorized_keys"'

# 確認公鑰行數已增加（未覆蓋原有金鑰）
ssh kindle 'grep -v "^$" /mnt/us/jobman/ssh/etc/dropbear/authorized_keys | wc -l'
```

#### 5.4 在樹莓派（`<user>`）設定 `~/.ssh/config` 並驗證免密碼指令

```bash
mkdir -p ~/.ssh && chmod 700 ~/.ssh
cat >> ~/.ssh/config << 'EOF'

Host kindle
  HostName <kindle-ip>
  User root
  IdentityFile ~/.ssh/id_eink
  IdentitiesOnly yes
EOF
chmod 600 ~/.ssh/config

# 首次連線確認指紋寫入 known_hosts（輸入 yes）
ssh kindle 'echo OK && uname -m'

# 驗證非互動式 BatchMode（模擬後端實際呼叫方式，須無提示直接輸出 OK 與 armv7l）
ssh -o BatchMode=yes kindle 'echo OK && uname -m'
```

#### 5.5 後台端到端行程同步驗證
1. 以手機或電腦開啟 `http://<pi-ip>:3000` → **「電子紙裝置」**。
2. 確認 Kindle 裝置的 Wi-Fi SSH 主機填 `kindle`（下拉選單會自動載入 `~/.ssh/config`）。
3. 在 Standalone 卡片點 **「重新整理狀態」** 確認通訊正常，再點 **「同步最新地點與行程」**。
4. 確認電子紙螢幕約 2 秒內熱重載更新畫面後，拔除充電線即可恢復純電池深度休眠。

---

### Step 6（選配）：搭配 Tailscale 外部安全存取

若希望外出時也能以手機瀏覽預覽圖或提前維護行程：
1. 在樹莓派與手機安裝並登入 [Tailscale](https://tailscale.com/)（無需在路由器開啟任何 Port Forwarding，亦不需暴露公網）。
2. 手機開啟 `http://<樹莓派Tailscale-IP>:3000` 即可操作後台，或直接書籤 `http://<樹莓派Tailscale-IP>:3000/api/render/eink.png?preview=1` 快速檢視看板預覽。

---

## Part B：更新與日常維護（Upgrade & Maintenance）

### 1. 標準版本更新（npm 正式版）

```bash
# 1. 更新前備份資料庫（安全習慣）
cp /home/<user>/.reink-weather/weather.sqlite \
   /home/<user>/.reink-weather/weather.sqlite.bak.$(date +%Y%m%d-%H%M)

# 2. 更新全域套件至最新版
sudo npm install -g reink-weather@latest

# 3. 重啟服務（會觸發 SIGTERM 優雅關閉 SQLite 後重啟）
sudo systemctl restart reink-weather

# 4. 驗證新版本日誌與健康狀態
journalctl -u reink-weather -n 20 --no-pager
curl -s http://127.0.0.1:3000/api/health
```

> **版本回滾**：若新版有異常，可直接指定舊版號降回並重啟：
> ```bash
> sudo npm install -g reink-weather@<舊版號>
> sudo systemctl restart reink-weather
> ```

---

### 2. 未發版測試更新（從開發機直接推送 `.tgz` 測試包）

尚未發佈至 npm、但想先在樹莓派實機驗證本機修改時，無需改裝 git 或 pnpm，可直接打包安裝：

```bash
# [在開發機] 建置並打包 CLI tarball
pnpm build:cli
npm pack ./packages/cli
# 產出類似 reink-weather-0.2.0.tgz

# [在開發機] 上傳至樹莓派暫存目錄
scp ./reink-weather-*.tgz <rpi-alias>:/tmp/

# [在樹莓派] 覆蓋安裝、重啟並清理暫存檔
sudo npm install -g /tmp/reink-weather-*.tgz
rm -f /tmp/reink-weather-*.tgz
sudo systemctl restart reink-weather
journalctl -u reink-weather -n 20 --no-pager

# （或直接從開發機一行遠端執行：因遠端 sudo 需互動輸入密碼，請務必加上 -t 分配 TTY）
ssh -t <rpi-alias> 'sudo npm install -g /tmp/reink-weather-*.tgz && rm -f /tmp/reink-weather-*.tgz && sudo systemctl restart reink-weather'
```

> 若日後進入高頻密集開發測試期，亦可切換為 `rsync` + `pnpm install --prod` 部署模式，詳見 [部署指引與參考](./deployment-and-reference.md#linux樹莓派部署指引)。

---

### 3. 修改 `.env` 環境變數

調整 `CWA_API_KEY`、`SYNTHESIS_TOMORROW_SWITCH_HOUR`、`EINK_ALLOWED_HOSTS` 等設定後，重啟服務即可生效：

```bash
nano /home/<user>/.reink-weather/.env
sudo systemctl restart reink-weather
journalctl -u reink-weather -n 20 --no-pager
```

---

### 4. SQLite 資料庫備份與還原（WAL 模式注意事項）

`reink-weather` 使用 SQLite WAL 模式（目錄下可能同時存在 `weather.sqlite`、`weather.sqlite-wal`、`weather.sqlite-shm`）。為確保備份一致性，建議**停機冷備份**（最單純）或使用 `sqlite3 .backup`：

```bash
# 完整冷備份（服務停止僅約 1–2 秒，SQLite 會自動 checkpoint 合併 WAL）
sudo systemctl stop reink-weather
cp /home/<user>/.reink-weather/weather.sqlite ~/reink-backup-$(date +%Y%m%d).sqlite
sudo systemctl start reink-weather
```

**還原步驟**：
```bash
sudo systemctl stop reink-weather
rm -f /home/<user>/.reink-weather/weather.sqlite-wal /home/<user>/.reink-weather/weather.sqlite-shm
cp ~/reink-backup-<日期>.sqlite /home/<user>/.reink-weather/weather.sqlite
chown <user>:<user> /home/<user>/.reink-weather/weather.sqlite
sudo systemctl start reink-weather
```

---

### 5. 常用監控、系統更新與排錯清單

#### 常用維運指令

```bash
# 檢查服務運行狀態與記憶體用量
sudo systemctl status reink-weather --no-pager

# 即時追蹤服務日誌（Ctrl+C 退出）
journalctl -u reink-weather -f

# 查詢最近 1 小時的錯誤或警告紀錄
journalctl -u reink-weather --since "1 hour ago" --no-pager

# 定期更新 Ubuntu 系統安全套件（含 Node.js 24 小版本更新）
sudo apt-get update && sudo apt-get upgrade -y
```

#### 常見問題排錯對照

| 症狀 | 常見原因 | 排除方式 |
| --- | --- | --- |
| 後台同步行程逾時或連線被拒 | 1. Kindle 仍在深度休眠（Wi-Fi 斷電）<br>2. Kindle IP 變動<br>3. `known_hosts` 未建立或服務帳號與測 SSH 帳號不同 | 1. 插上任意充電頭等約 10 秒再按同步<br>2. 確認路由器 DHCP 固定 IP 與 `~/.ssh/config` 一致<br>3. 以 `<user>` 身分執行 `ssh -o BatchMode=yes kindle 'echo OK'` 實測 |
| 後台讀不到 `~/.ssh/config` 下拉建議 | `systemd` `User=` 與放置 `.ssh/config` 的帳號不一致 | 檢查 `/etc/systemd/system/reink-weather.service` 的 `User=` 與 `Environment=HOME=` 是否指向同一帳號 |
| 手機預覽圖中文字顯示方塊或異常 | 未安裝系統中文字型 | 執行 `sudo apt-get install -y fonts-noto-cjk` 並重啟服務 |
| `smart_day` 晚間切換時間偏差 8 小時 | 樹莓派系統時區仍為 `UTC` | 執行 `sudo timedatectl set-timezone Asia/Taipei` 並 `sudo systemctl restart reink-weather` |
| 更新套件後 `reink-weather` 無法啟動 | 舊 Node 版本或設定檔語法錯誤 | 以 `journalctl -u reink-weather -n 50 --no-pager` 查看錯誤訊息並確認 `node -v` ≥ `v24.0.0` |

---

## 相關文件

- [部署指引、環境變數與 API 端點參考](./deployment-and-reference.md)
- [電子紙裝置使用與擴充指南（Kindle / Kobo / 自訂裝置）](./eink-devices.md)
- [Kobo / Kindle Standalone 無伺服器獨立運作指南](./standalone-kobo.md)
