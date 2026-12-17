# Keamanan — 9Router Rust

## Model ancaman singkat

9Router adalah gateway lokal ke banyak layanan AI: ia memegang kredensial upstream,
password dashboard, dan kunci gateway. Ancaman utama: akses jaringan tak diinginkan
ke dashboard/gateway, kebocoran secret lewat log/UI, SSRF ke jaringan internal,
dan penyalahgunaan MITM (CA lokal).

## Kontrol yang diterapkan

1. **Password dashboard**: disimpan sebagai bcrypt (`password`, kompatibel legacy)
   dan Argon2id (`passwordHash`); verifikasi Argon2id-first. Password default
   `"123456"` hanya berlaku dari loopback dan selalu disarankan diganti;
   akses jarak jauh dengan default ditolak (`mustChangePassword`).
2. **Sesi**: JWT HS256 24 jam, cookie `auth_token` httpOnly + SameSite=Lax (+`Secure`
   bila `AUTH_COOKIE_SECURE=true` atau di belakang HTTPS). Secret dari env `JWT_SECRET`
   atau file 0600 `<DATA_DIR>/jwt-secret` (legacy-compatible).
3. **Login hardening**: lockout eskalasi per IP (5 gagal → 30s/120s/600s/1800s),
   rate-limit middleware 30 percobaan/menit, securityLog untuk setiap kegagalan/lock.
4. **Gateway auth**: API key `sk-{machineId}-{keyId6}-{crc8}` (HMAC), lookup SHA-256,
   validasi aktif/expiry/IP whitelist/model ACL/hidden models/RPM/TPM/concurrency/
   kuota token/kuota request/budget harian. Key lama (`sk-{random}`) tetap diterima.
5. **Real IP anti-spoof**: header forwarding hanya dipercaya dari peer loopback
   (porting `custom-server.js` legacy); header internal `x-9r-*` dari klien dibuang/dihitung ulang.
6. **Header respons**: `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`,
   `Referrer-Policy: no-referrer`, versi di `x-9router-version`. CORS dari settings
   (default `*` mengikuti legacy untuk tool lokal — persempit untuk deployment publik).
7. **SQL**: semua query memakai parameter binding; tidak ada pembangunan SQL dari input pengguna.
8. **SSRF**: `/v1/web/fetch` menolak host yang ter-resolve ke IP privat/loopback/link-local
   (override eksplisit `NINE_ROUTER_ALLOW_PRIVATE_FETCH=1` untuk dev terpercaya).
   Resolusi DNS diperiksa sebelum fetch.
9. **Secret handling**: file `jwt-secret`, `auth/cli-secret`, `connect.env`, backup config
   tool selalu 0600; mask API key di log/show (`sk-abc…wxyz` gaya connect);
   respons settings tidak pernah memuat `password`/`passwordHash`/`mitmSudoEncrypted`;
   nilai secret ter-mask (`…`) tidak menimpa secret asli saat edit koneksi.
10. **Audit**: perubahan settings dan shutdown tercatat di `auditLog` hash-chain
    (SHA-256 berantai); event keamanan di `securityLog`.
11. **MITM**: CA lokal hanya di `<DATA_DIR>/mitm/` (key 0600), entri hosts bertanda
    `# 9router-mitm` dan dibersihkan saat disable. Password sudo dipakai sekali
   lewat `sudo -S` dari env proses dan **tidak disimpan** di DB/settings.
12. **Tidak ada eksekusi installer dari jaringan**: tailscale-install & pxpipe-install
    mengembalikan instruksi manual (501) alih-alih `curl | sh` / `npm i -g` otomatis.
13. **SAML ACS menolak** assertion yang tidak terverifikasi tanda tangannya (501 +
    securityLog severity high). Memverifikasi XMLDSig secara benar membutuhkan
    kanonikalisasi C14n — menerima tanpa verifikasi akan menjadi celah auth bypass,
    sehingga sengaja dimatikan. Gunakan OIDC/password untuk SSO.

## Rekomendasi deployment

- Bind `127.0.0.1` dan letakkan di belakang reverse proxy HTTPS; jangan expose
  `0.0.0.0` ke internet langsung. Bila memakai Cloudflare Tunnel, aktifkan
  `tunnelDashboardAccess=false` di settings bila dashboard tidak boleh publik.
- Ganti password default segera; rotasikan API key yang pernah dibagikan.
- Jaga `<DATA_DIR>` izin 0700 dan file DB 0600 (DB memuat kredensial provider plaintext
  seperti legacy — enkripsi at-rest diserahkan ke disk OS).
- Periksa berkala `securityLog`/`auditLog` dari dashboard; aktifkan webhook `alert` bila perlu.

## Keterbatasan yang diketahui

- Kredensial provider di `providerConnections.data` plaintext (paritas legacy);
  kolom DEK legacy tidak dipakai Rust.
- SAML ACS nonaktif (lihat poin 13). OIDC adalah jalur SSO yang didukung penuh.
- MITM mengintersepsi antigravity & copilot; kiro/cursor diteruskan apa adanya
  (protokol eventstream native tidak di-decode ulang).
- Dashboard cookie tenant tunggal (satu admin) seperti legacy — belum ada multi-user RBAC.
