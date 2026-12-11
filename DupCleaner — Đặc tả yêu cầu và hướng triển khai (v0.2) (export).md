# DupCleaner — Đặc tả yêu cầu và hướng triển khai

*Bản nháp v0.5 · 10/12/2026 · Công cụ lọc và dọn file trùng cho Windows, chạy portable*

## 1. Mục tiêu

DupCleaner là ứng dụng Windows portable (một file exe) tìm và dọn file trùng lặp theo **nội dung chính xác**.

- Chỉ file có nội dung giống hệt từng byte mới được coi là trùng. Tên file và ngày sửa không ảnh hưởng kết quả.
- Quét nhanh trên thư mục rất lớn và cây thư mục phức tạp. Giao diện mượt, đẹp, tiếng Việt, dùng tốt trên nhiều màn hình.
- Dashboard thống kê trực quan; dọn theo từng file hoặc theo cả thư mục; xóa an toàn vào Thùng rác.
- Chỉ xóa hoặc đổi tên file, không sửa nội dung file.
- Không mở cổng mạng, không gọi mạng. Chạy từ USB, không cài đặt, không cần quyền admin.
- Giao diện hiển thị **Developed by GiangNV**.

## 2. Công nghệ và cổng kiểm tra M0

### 2.1 Công nghệ

| Hạng mục | Lựa chọn | Ghi chú |
| --- | --- | --- |
| Hệ điều hành | Windows 10 (đã cập nhật) hoặc Windows 11, x64 | Cần WebView2 Runtime: có sẵn trên Windows 11 và hầu hết Windows 10 đã cập nhật; thiếu thì hiện hướng dẫn cài |
| Lõi | Rust stable, cố định bằng `rust-toolchain.toml`; crate `dupcleaner-core` | Không phụ thuộc Tauri |
| Vỏ ứng dụng | Tauri v2 (WebView2) | IPC nội bộ giữa giao diện và lõi, không có server |
| Giao diện | HTML, CSS, JavaScript (ES modules) trong `web/` | Không bundler, không CDN, không framework; gọi Tauri qua API toàn cục (`withGlobalTauri`, xác nhận khi dựng); biểu đồ và treemap tự vẽ bằng SVG hoặc Canvas |
| Hash | `blake3` |  |
| Song song | `rayon`, `crossbeam-channel` |  |
| Duyệt thư mục | `jwalk` hoặc `walkdir` (chọn theo benchmark M0); crate `windows` cho file ID và reparse point |  |
| Lưu trữ | `rusqlite` với feature `bundled` | SQLite nhúng trong exe, không cần DLL ngoài |
| Thùng rác | crate `trash` |  |
| Hộp thoại, mở Explorer | `tauri-plugin-dialog`, `tauri-plugin-opener` |  |
| Test | `cargo test`, `proptest`, `tempfile` |  |
| Log | `tracing` |  |
| Build release | opt-level 3, lto, codegen-units 1, strip, panic abort | Chỉ xuất exe portable, không installer |
| Dữ liệu | Thư mục `data/` cạnh exe: cấu hình, cache, log, dữ liệu WebView2 |  |

Thêm crate hoặc gói npm ngoài bảng này phải hỏi trước.

### 2.2 Cổng kiểm tra M0 (phải đạt trước khi làm M1)

| Cổng | Tiêu chí |
| --- | --- |
| G1 | Không có cổng TCP lắng nghe thuộc tiến trình của ứng dụng (kiểm tra bằng `netstat -ano`) |
| G2 | Chạy được từ USB hoặc thư mục bất kỳ; mọi dữ liệu nằm trong `data/`; không ghi registry |
| G3 | Thả thư mục và ổ đĩa từ Explorer vào cửa sổ nhận đúng đường dẫn đầy đủ; kéo thả trong giao diện bằng Pointer Events hoạt động |
| G4 | Kéo cửa sổ giữa hai màn hình khác DPI (100%, 150%, 200%): chữ và bố cục không mờ, không vỡ; thử thêm trường hợp hai màn hình dùng GPU khác nhau nếu có máy |
| G5 | Gõ tiếng Việt (Telex, VNI; bộ gõ Windows và Unikey) trong ô tìm kiếm không lỗi, hiển thị đúng dấu |
| G6 | Kích thước và bộ nhớ (giả định, chỉnh sau khi đo): exe release không quá 15 MB; tổng bộ nhớ của ứng dụng và các tiến trình WebView2 khi nhàn rỗi không quá 250 MB, khi hiển thị 100 nghìn nhóm không quá 400 MB |
| G7 | Tốc độ (giả định, chỉnh sau khi đo): liệt kê 1 triệu file trong tối đa 60 giây trên SSD; băm BLAKE3 không là nút thắt so với tốc độ đọc của ổ NVMe |
| G8 | Workflow CI build được exe trên `windows-latest` và xuất artifact |

Nếu không đạt G1 đến G5, ghi ADR và chọn phương án giao diện khác (Slint native hoặc WPF) trước khi sang M1.

## 3. Chức năng

| Mã | Chức năng | Ưu tiên | Mốc |
| --- | --- | --- | --- |
| FR-01 | Chọn phạm vi quét: (a) nút Thêm thư mục mở hộp thoại, chọn được nhiều thư mục; (b) dán hoặc gõ đường dẫn; (c) kéo thả thư mục hoặc ổ đĩa từ Explorer; (d) danh sách ổ đĩa (nội bộ, ngoài, mạng) kèm dung lượng để chọn nhanh; (e) danh sách thư mục gốc, bật hoặc tắt, xóa từng mục; (f) nhớ các đường dẫn gần đây | Must | M1 |
| FR-02 | Loại trừ: thư mục loại trừ (chọn cùng cách như FR-01), mẫu tên (glob), size tối thiểu (mặc định bỏ file 0 byte), file ẩn và hệ thống | Must | M1 |
| FR-03 | Bộ lọc quét: loại file (ảnh, video, tài liệu, nhạc, nén, đuôi tùy chỉnh), size tối thiểu và tối đa, khoảng ngày sửa, độ sâu thư mục | Must | M1 |
| FR-04 | Quét song song theo mục 6.1; tạm dừng, tiếp tục, hủy; tiến độ thời gian thực (số file, dung lượng, giai đoạn, tốc độ, thời gian còn lại ước tính) | Must | M1 |
| FR-05 | Chế độ quét Trùng nội dung (mặc định): chỉ hiện nhóm đã xác minh từng byte | Must | M1 |
| FR-06 | Nhận dạng loại file theo chữ ký (header); cảnh báo khi đuôi không khớp | Should | M1 |
| FR-07 | Cache kết quả; quét lại chỉ xử lý file đã đổi | Should | M3 |
| FR-08 | Dashboard: tổng file đã quét, số nhóm trùng, số file trùng, dung lượng thu hồi được, biểu đồ theo nhóm loại, top thư mục nhiều file trùng nhất | Must | M1 |
| FR-09 | Danh sách nhóm trùng cuộn ảo; sắp xếp (dung lượng thu hồi, số bản, size, tên); lọc (loại, size, thư mục); tìm theo tên hoặc đường dẫn | Must | M1 |
| FR-10 | Xem trước ảnh và văn bản; mở file; mở vị trí trong Explorer; sao chép đường dẫn | Should | M2 |
| FR-11 | Cây thư mục kèm dung lượng trùng từng nhánh và treemap | Should | M3 |
| FR-12 | Giao diện tiếng Việt (có sẵn tiếng Anh); theme sáng, tối, theo hệ thống | Must | M1 |
| FR-13 | Hiển thị **Developed by GiangNV** và số phiên bản ở chân thanh bên và màn hình Giới thiệu | Must | M1 |
| FR-14 | Chọn thủ công; chọn hàng loạt theo quy tắc giữ (cũ nhất, mới nhất, đường dẫn ngắn nhất, thư mục ưu tiên) | Must | M2 |
| FR-15 | Kế hoạch dọn (dry-run): xem danh sách file sẽ xóa và dung lượng thu hồi trước khi thực thi | Must | M2 |
| FR-16 | Thực thi: Thùng rác (mặc định) hoặc xóa vĩnh viễn (tắt mặc định, xác nhận hai lần). Ổ không có Thùng rác: cảnh báo hoặc chuyển vào thư mục cách ly cùng ổ | Must | M2 |
| FR-17 | Thư mục bảo vệ: không file nào trong đó bị xóa | Must | M2 |
| FR-18 | Nhật ký hành động; xuất danh sách nhóm trùng ra CSV hoặc JSON | Should | M2 |
| FR-19 | Dọn theo thư mục (mục 6.4) | Must | M3 |
| FR-20 | Kéo thả trong giao diện giữa vùng Giữ và vùng Xóa | Should | M3 |
| FR-21 | Chế độ quét Trùng tên: chỉ xem và đổi tên; chỉ nhóm đã xác minh cùng nội dung mới được xóa | Should | M5 |
| FR-22 | Đổi tên file: đơn lẻ hoặc hàng loạt có xem trước, không ghi đè | Could | M5 |
| FR-23 | Gửi file đã chọn tới công cụ ngoài đã cấu hình; xuất danh sách cho ứng dụng khác | Should | M5 |
| FR-24 | Chế độ quét Thư mục trùng | Could | Sau M5 |

## 4. Yêu cầu phi chức năng

| Mã | Yêu cầu | Nội dung |
| --- | --- | --- |
| NFR-01 | Portable | Một exe và thư mục `data/` cạnh exe; không cài đặt, không quyền admin, không ghi registry; chạy được từ USB |
| NFR-02 | Tốc độ quét | Mục tiêu (giả định, chỉnh sau khi đo): liệt kê 1 triệu file tối đa 60 giây trên SSD; băm và so sánh không là nút thắt so với tốc độ đọc của ổ |
| NFR-03 | Tối ưu I/O | Chỉ đọc nội dung file trong nhóm cùng size và đã qua lọc nhanh; đọc tuần tự với bộ đệm lớn; HDD dùng 1 đến 2 luồng đọc, SSD và NVMe dùng nhiều luồng; hồ sơ I/O tự nhận hoặc chọn tay |
| NFR-04 | Bộ nhớ | Chỉ mục nằm trong SQLite trên đĩa; giao diện chỉ tải từng trang kết quả, không giữ toàn bộ kết quả trong bộ nhớ |
| NFR-05 | Giao diện mượt | Cuộn ảo, cuộn mượt với hàng trăm nghìn dòng; tiến độ cập nhật tối đa 10 lần mỗi giây; việc nặng chạy ở lõi Rust, JavaScript chỉ hiển thị; tránh hiệu ứng nặng (`backdrop-filter`, nhiều lớp bóng đổ, animation làm đổi bố cục); tôn trọng `prefers-reduced-motion` |
| NFR-06 | Đa màn hình và DPI | Hiển thị đúng ở 100%, 125%, 150%, 200%; kéo cửa sổ sang màn hình khác DPI không mờ hay vỡ bố cục; cho phép mở nhiều cửa sổ |
| NFR-07 | Giao diện đẹp, nhất quán | Biến CSS cho màu, khoảng cách, bo góc; lưới 4 hoặc 8 px; font hệ thống; biểu tượng SVG nội tuyến; trạng thái rỗng, đang tải, lỗi rõ ràng; theme sáng và tối |
| NFR-08 | Đường dẫn | Hỗ trợ đường dẫn dài hơn 260 ký tự, tên Unicode, ký tự đặc biệt |
| NFR-09 | Độ tin cậy | File khóa hoặc thiếu quyền được ghi nhận và bỏ qua, không dừng quét; quét tiếp tục được sau khi tắt đột ngột nhờ cache |
| NFR-10 | Bảo mật | Không mở cổng mạng, không gọi mạng; CSP chặt; không bật plugin http hay shell; capabilities của Tauri chỉ cấp tối thiểu |
| NFR-11 | Bảo trì | Lõi tách khỏi Tauri, build và test được trên Linux; mỗi module một trách nhiệm; độ bao phủ test của scan, hash, verify, rules, actions tối thiểu 80% |
| NFR-12 | Quan sát | Log có cấp độ; đo thời gian từng giai đoạn (liệt kê, lọc nhanh, so sánh); xuất được |

## 5. Quy tắc an toàn dữ liệu

| Mã | Quy tắc |
| --- | --- |
| SR-01 | Mỗi nhóm trùng luôn còn ít nhất một bản. Kiểm tra ở lõi ngay trước khi thực thi, không chỉ ở giao diện. |
| SR-02 | Mặc định dry-run: mọi thao tác xóa tạo kế hoạch trước, người dùng xem rồi mới xác nhận. |
| SR-03 | Mặc định chuyển vào Thùng rác. Xóa vĩnh viễn phải bật riêng và xác nhận lần hai. Ổ không có Thùng rác (nhiều ổ mạng và USB): cảnh báo trước khi thực thi, hoặc chuyển vào thư mục cách ly trên cùng ổ. |
| SR-04 | Trước khi xóa kiểm tra lại: file còn tồn tại, size và thời gian sửa chưa đổi, bản giữ lại vẫn đọc được. |
| SR-05 | Chỉ nhóm đã xác minh từng byte mới hiển thị là trùng và cho phép xóa. Công tắc tắt xác minh (chủ yếu để quét nhanh trên HDD) đánh dấu nhóm chưa xác minh, và nhóm đó vẫn bị xác minh lại ngay trước khi xóa. |
| SR-06 | Không đi theo symlink và junction. Không quét hoặc xóa trong thư mục hệ thống (Windows, Program Files, thư mục gốc ổ đĩa hệ thống). |
| SR-07 | Hard link của cùng một file không tính là trùng (xóa không thu hồi dung lượng); nhận biết bằng file ID. |
| SR-08 | Thư mục bảo vệ không bao giờ vào kế hoạch xóa. |
| SR-09 | Nhật ký hành động (đường dẫn, hash, thời điểm, kết quả) ghi trước khi thực thi và không mất khi crash. |
| SR-10 | Module `actions` có test bắt buộc; thay đổi trong `actions` và `rules` cần người duyệt (CODEOWNERS). |
| SR-11 | Chế độ quét theo tên không bao giờ tạo kế hoạch xóa cho file chưa xác minh trùng nội dung. |
| SR-12 | Công cụ ngoài chỉ chạy khi người dùng đã cấu hình và kích hoạt; đường dẫn truyền bằng danh sách tham số, không ghép chuỗi lệnh. |

## 6. Thiết kế lõi

### 6.1 Thuật toán so nội dung

1. **Liệt kê** song song theo thư mục: ghi đường dẫn, size, thời gian sửa, thuộc tính; bỏ reparse point.
2. **Lọc và nhóm theo size:** áp bộ lọc loại, size, ngày, thư mục; bỏ file nhỏ hơn ngưỡng; bỏ nhóm chỉ có một file.
3. **File ID:** chỉ lấy cho file nằm trong nhóm cùng size, để loại hard link của cùng một file.
4. **Lọc nhanh:** so hash của 64 KB đầu và 64 KB cuối để loại file khác nhau mà không phải đọc cả file.
5. **So sánh đầy đủ**, theo hồ sơ I/O:
   - **SSD, NVMe:** so theo khối tăng dần. Đọc đồng thời từng khối 1 MB của các file trong nhóm, so từng byte với file chuẩn; file nào khác thì tách khỏi nhóm ngay. Mỗi file được đọc tối đa một lần và dừng sớm khi khác. Đồng thời tính BLAKE3 toàn file để lưu cache. Nhóm lớn xử lý theo lô, giới hạn số file mở cùng lúc.
   - **HDD:** đọc tuần tự từng file một lần để tính BLAKE3 (tránh đầu đọc nhảy), gom theo hash, rồi so byte các nhóm còn lại.
6. **Kết quả:** nhóm đã xác minh (`verified = true`). Thống kê và ghi cache (khóa: đường dẫn, size, thời gian sửa, file ID).
7. **Thống kê theo nhóm loại** dùng đuôi file cho toàn bộ file; chữ ký file chỉ đọc cho file đã nghi trùng, để không tốn thêm lượt đọc đĩa.

### 6.2 Đặc thù Windows

- File ID qua `GetFileInformationByHandle` (crate `windows`); bỏ qua reparse point.
- Đường dẫn dài: dựa vào xử lý của thư viện chuẩn Rust, có test bắt buộc.
- Thùng rác qua crate `trash`; kiểm tra ổ có Thùng rác hay không (SR-03).
- File đang bị khóa: bỏ qua và ghi log. Mở file ở chế độ chia sẻ đọc để không chặn ứng dụng khác.
- Ổ mạng: đọc chậm, giới hạn luồng và cảnh báo người dùng.

### 6.3 Chế độ quét

| Chế độ | Cách nhóm | Được xóa |
| --- | --- | --- |
| Trùng nội dung (mặc định) | Theo thuật toán 6.1 | Có |
| Trùng tên | Theo tên file đầy đủ (gồm đuôi), không phân biệt hoa thường. Gắn nhãn *cùng tên, cùng nội dung* (đã xác minh) hoặc *cùng tên, khác nội dung* (có thể là hai phiên bản) | Chỉ nhóm cùng nội dung đã xác minh (SR-11) |
| Thư mục trùng (sau) | Hai thư mục trùng khi tập nội dung file bên trong (đệ quy) giống hệt. Chế độ chặt so cả đường dẫn tương đối, chế độ lỏng chỉ so nội dung | Có, sau xác minh |

### 6.4 Quy tắc dọn

1. **Chọn bản giữ** khi có nhiều ứng viên, theo thứ tự: (a) bản trong thư mục bảo vệ; (b) bản trong thư mục ưu tiên, theo thứ tự khai báo; (c) theo quy tắc giữ (cũ nhất, mới nhất, đường dẫn ngắn nhất); (d) so đường dẫn theo thứ tự từ điển, để kết quả giống nhau mỗi lần chạy.
2. **Xóa trong thư mục X (`delete_in_target`):** với mỗi nhóm có ít nhất một bản nằm ngoài X và không bị bảo vệ, mọi bản trong X (kể cả thư mục con) vào kế hoạch xóa. Nhóm có toàn bộ bản nằm trong X bị bỏ qua mặc định; khi người dùng bật tùy chọn riêng thì giữ một bản theo quy tắc giữ và xóa phần còn lại.
3. **Giữ trong thư mục X (`keep_in_target`):** giữ mọi bản trong X, xóa mọi bản ngoài X không bị bảo vệ. Nhóm không có bản nào trong X thì bỏ qua.
4. Bản trong thư mục bảo vệ không bao giờ vào kế hoạch xóa; nhóm có toàn bộ bản được bảo vệ thì bỏ qua.
5. Sau khi áp dụng, lõi kiểm tra lại SR-01. Vi phạm thì từ chối kế hoạch (`SR01_LAST_COPY`), không tự sửa.
6. **Đổi tên:** luôn có bước xem trước; không ghi đè file có sẵn; gợi ý hậu tố số khi trùng tên; ghi vào nhật ký.

## 7. Kiến trúc và dữ liệu

### 7.1 Thành phần

- `web/`: giao diện. Gọi lõi bằng `invoke`, nhận tiến độ bằng sự kiện. Không đọc đĩa trực tiếp.
- `src-tauri/`: lệnh Tauri (commands), sự kiện, cấu hình cửa sổ (bật kéo thả gốc), capabilities, CSP. Không chứa logic nghiệp vụ.
- `crates/dupcleaner-core`: các module `scan`, `hash`, `verify`, `rules`, `plan`, `actions`, `store`, `export`, `models`. Phần chỉ chạy trên Windows nằm sau `#[cfg(windows)]` và có trait để test bằng bản giả trên Linux.

### 7.2 Lệnh IPC (chi tiết ở Phụ lục B)

| Lệnh | Việc |
| --- | --- |
| `list_drives` | Liệt kê ổ đĩa (nội bộ, ngoài, mạng), dung lượng, có Thùng rác hay không |
| `start_scan`, `pause_scan`, `resume_scan`, `cancel_scan` | Điều khiển quét; tiến độ qua sự kiện `scan-progress`, kết thúc qua `scan-finished` |
| `get_summary` | Số liệu dashboard |
| `get_groups` | Nhóm trùng phân trang, sắp xếp, lọc |
| `get_children` | Con của một thư mục (cây thư mục, treemap) |
| `build_plan` | Tạo kế hoạch dọn (dry-run), kiểm tra SR |
| `execute_plan` | Thực thi kế hoạch đã xem; tiến độ qua sự kiện |
| `preview_file`, `reveal_in_explorer` | Xem trước; mở vị trí trong Explorer |
| `rename_preview`, `rename_apply` | Đổi tên |
| `export_list`, `run_external_tool` | Xuất danh sách; gửi file tới công cụ ngoài |
| `get_settings`, `save_settings` | Cài đặt |

### 7.3 Dữ liệu

SQLite, file `data/cache.db`:

| Bảng | Cột chính |
| --- | --- |
| `scans` | id, started\_at, finished\_at, status, mode, roots\_json, options\_json |
| `files` | id, scan\_id, path, size, mtime\_ns, file\_id, volume\_serial, head\_tail\_hash, full\_hash, signature, protected |
| `groups` | id, scan\_id, hash, size, file\_count, reclaimable\_bytes, verified |
| `file_hash_cache` | path, size, mtime\_ns, file\_id, full\_hash, verified\_group |
| `plans` | id, created\_at, mode, action, items\_json, status (draft, executed, expired) |
| `action_log` | id, ts, plan\_id, path, hash, action, result, error |

Khóa cache là bộ bốn (path, size, mtime\_ns, file\_id); đổi một trong bốn thì xử lý lại. Hash BLAKE3 và trạng thái xác minh được tái sử dụng cho nhóm file có fingerprint không đổi; cache được lưu trong cùng giao dịch với kết quả quét. `action_log` ghi trước khi thực thi (SR-09), dùng chế độ ghi bền (WAL, đồng bộ khi commit).

### 7.4 Cài đặt (`data/config.json`)

| Khóa | Mặc định | Ý nghĩa |
| --- | --- | --- |
| `language` | vi | vi hoặc en |
| `theme` | auto | auto, light, dark |
| `scan.defaultMode` | content | content, name, folder |
| `scan.minSize` | 1 | Size tối thiểu (byte) |
| `scan.ioProfile` | auto | auto, hdd, ssd |
| `scan.verifyBytes` | true | Xác minh từng byte (SR-05) |
| `scan.partialHashBytes` | 65536 | Kích thước vùng đầu và cuối cho lọc nhanh |
| `scan.excludeDirs`, `scan.excludeGlobs` | rỗng | Loại trừ |
| `scan.protectedDirs` | rỗng | Thư mục bảo vệ (SR-08) |
| `recentRoots` | rỗng | Đường dẫn quét gần đây |
| `actions.defaultAction` | recycle | recycle hoặc quarantine |
| `actions.allowPermanentDelete` | false | Cho phép xóa vĩnh viễn |
| `externalTools` | rỗng | Danh sách công cụ ngoài: tên, đường dẫn exe, tham số có `{path}` |

## 8. Giao diện

- **Màn hình:** Quét (chọn phạm vi, loại trừ, bộ lọc, chế độ), Dashboard, Nhóm trùng, Cây thư mục và treemap, Kế hoạch dọn, Nhật ký, Cài đặt, Giới thiệu.
- **Bố cục:** thanh bên trái (tự thu gọn khi cửa sổ hẹp), vùng nội dung co giãn bằng grid và flex; danh sách có thể mở ở cửa sổ riêng.
- **Chọn phạm vi quét:** theo FR-01. Mỗi thư mục gốc hiển thị đường dẫn, dung lượng ước tính, nút bật hoặc tắt và nút xóa; có vùng thả rõ ràng.
- **Kéo thả:** từ Explorer vào cửa sổ dùng sự kiện kéo thả gốc của Tauri (cho đường dẫn đầy đủ). Vì bật kéo thả gốc thì HTML5 drag-and-drop không dùng được trên Windows, kéo thả trong giao diện phải viết bằng Pointer Events.
- **Dashboard:** thẻ số liệu, biểu đồ cột hoặc donut theo nhóm loại, danh sách top thư mục, treemap; tự vẽ SVG hoặc Canvas.
- **Danh sách:** cuộn ảo (chỉ dựng phần tử đang hiển thị), tải dữ liệu theo trang qua `get_groups`; hàng nhóm mở rộng để xem các bản; chọn bằng ô tick, phím Space, Shift và nhấp; phím Delete đưa vào kế hoạch chứ không xóa ngay.
- **Hiệu năng:** dùng ủy quyền sự kiện thay vì gắn sự kiện từng hàng; gộp cập nhật tiến độ theo `requestAnimationFrame`, tối đa 10 lần mỗi giây.
- **Ngôn ngữ và theme:** chuỗi trong `web/i18n/vi.json` và `en.json`; theme bằng biến CSS.
- **Tác giả:** chân thanh bên luôn hiện **Developed by GiangNV** cùng số phiên bản; màn hình Giới thiệu hiện đầy đủ.

## 9. Kiểm thử và lộ trình

### 9.1 Kiểm thử

- **Unit:** quy tắc giữ và dọn (`proptest`: không bao giờ xóa hết một nhóm); lọc nhanh; so sánh theo khối với file chỉ khác một byte ở đầu, giữa, cuối; nhóm cùng size khác nội dung.
- **Integration (`tempfile`):** tên Unicode, đường dẫn dài, hard link, junction và symlink, file bị khóa, file đổi giữa lúc quét và lúc xóa, ổ không có Thùng rác (giả lập).
- **Dữ liệu lớn:** `tools/gendata` sinh cây thư mục 100 nghìn, 500 nghìn, 1 triệu file với tỉ lệ trùng cấu hình được.
- **Thủ công:** hai màn hình khác DPI, kéo thả từ Explorer, gõ tiếng Việt, chạy từ USB, ổ mạng.

### 9.2 Lộ trình và nghiệm thu

| Mốc | Nội dung | Tiêu chí hoàn thành |
| --- | --- | --- |
| M0 | Khung dự án, CI, prototype đo | Đạt G1 đến G8; có `docs/m0-report.md`; ADR xác nhận chọn Tauri |
| M1 | Lõi chỉ đọc: FR-01 đến FR-06, FR-08, FR-09, FR-12, FR-13 (chưa có xóa) | Quét 500 nghìn file không lỗi; bộ dữ liệu test có nhóm trùng đã biết cho kết quả đúng 100%; không gộp hai file chỉ khác một byte; mọi nhóm hiển thị đều đã xác minh; không còn chuỗi giao diện cứng trong JS; chọn thư mục bằng hộp thoại, dán đường dẫn, kéo thả đều dùng được |
| M2 | Dọn an toàn: FR-10, FR-14 đến FR-18 | SR-01 đến SR-12 đều có test; không mất dữ liệu trong bộ test; dry-run khớp kết quả thực thi |
| M3 | Trải nghiệm: FR-07, FR-11, FR-19, FR-20 | Checklist đa màn hình đạt; quét lại nhanh hơn rõ rệt nhờ cache |
| M4 | Phát hành tự động | Gắn tag tạo Release có exe, zip, SHA256 hoàn toàn bằng workflow; exe chạy từ USB |
| M5 | FR-21 đến FR-23 | Test SR-11 đạt; danh sách xuất ra dùng được với ứng dụng khác |

## 10. Quy trình GitHub, Claude và Copilot

### 10.1 CI/CD

| Workflow | Kích hoạt | Việc làm |
| --- | --- | --- |
| `ci.yml` | Mỗi push và PR | Job Linux: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test -p dupcleaner-core`. Job Windows (`windows-latest`): clippy và test toàn workspace, build release không đóng gói installer, tải exe lên artifact |
| `release.yml` | Gắn tag `vX.Y.Z` | Build trên `windows-latest`, gắn số phiên bản từ tag, nén zip, tính SHA256, tạo GitHub Release kèm ghi chú |
| `claude.yml` | Nhắc `@claude` trong issue hoặc PR | Chạy Claude Code Action |
| `bench.yml` | Hằng tuần hoặc thủ công | Dùng gendata, đo thời gian quét, bộ nhớ, kích thước exe; cảnh báo nếu xấu đi quá ngưỡng |
| `dependabot.yml` | Hằng tuần | Cập nhật crate và GitHub Actions |
| `copilot-setup-steps.yml` | Khi Copilot coding agent chạy | Cài toolchain Rust cho agent |

- Cache `~/.cargo` và thư mục `target` giữa các lần chạy.
- **Chi phí:** repo công khai dùng runner chuẩn miễn phí; repo riêng tư tính phút theo gói (GitHub Free 2.000 phút mỗi tháng, Pro 3.000) và runner Windows tính gấp đôi runner Linux. Chạy phần lớn kiểm tra ở job Linux, chỉ build và test phụ thuộc Windows ở job Windows.
- **Ký số:** exe chưa ký có thể bị SmartScreen hoặc phần mềm diệt virus cảnh báo. Giai đoạn dùng cá nhân: kèm SHA256 và build lại được từ tag; khi phát cho người khác, cân nhắc ký số.
- **Phiên bản:** Conventional Commits kèm release-please để tự lên phiên bản (tùy chọn).

### 10.2 Hướng dẫn chung cho AI

- `AGENTS.md` là nguồn chính (Phụ lục C); `CLAUDE.md` một dòng trỏ tới nó.
- Copilot coding agent đọc `.github/copilot-instructions.md`, `.github/instructions/**/*.instructions.md`, `AGENTS.md`, `CLAUDE.md`. Dùng file theo đường dẫn riêng cho `crates/dupcleaner-core/src/actions` (an toàn) và `web/` (giao diện).
- Copilot coding agent mặc định chạy trên môi trường Linux. Có thể chuyển sang Windows bằng `runs-on` trong `copilot-setup-steps.yml`, nhưng tường lửa tích hợp của agent không tương thích với Windows nên GitHub khuyên dùng runner tự quản. Vì vậy giao cho agent các việc ở lõi (chạy `cargo test` trên Linux được); phần Tauri và giao diện kiểm chứng bằng CI trên Windows.

### 10.3 Quy tắc làm việc

1. Một issue, một nhánh, một agent. Không để hai agent sửa cùng file.
2. Viết issue như một prompt (Phụ lục D): mục tiêu, tiêu chí nghiệm thu, file liên quan, cách chạy test, điều không được làm.
3. Agent không tự merge. Branch protection yêu cầu CI xanh và một người duyệt.
4. Thay đổi trong `actions` và `rules` cần người duyệt qua CODEOWNERS.
5. Quyết định kiến trúc lớn ghi ADR ngắn trong `docs/adr/`.
6. Tối ưu hiệu năng phải kèm số đo từ benchmark.
7. Giữ `AGENTS.md` ngắn; thêm quy tắc khi agent lặp lại một lỗi.

## Phụ lục A. Cấu trúc repo

```text
dupcleaner/
├─ Cargo.toml                    (workspace)
├─ rust-toolchain.toml
├─ AGENTS.md  CLAUDE.md  SPEC.md  README.md
├─ crates/
│  └─ dupcleaner-core/           (Rust thuần, không phụ thuộc Tauri)
│     └─ src/  scan/ hash/ verify/ rules/ plan/ actions/ store/ export/ models/
├─ src-tauri/                    (Tauri v2: commands, sự kiện, cửa sổ, capabilities, CSP)
├─ web/                          (index.html, css/, js/, i18n/vi.json, i18n/en.json)
├─ tools/gendata/                (tạo dữ liệu test lớn, prototype đo)
├─ tests/
├─ docs/adr/  docs/m0-report.md
└─ .github/
   ├─ workflows/   (ci.yml, release.yml, claude.yml, bench.yml, copilot-setup-steps.yml)
   ├─ instructions/  (*.instructions.md)
   ├─ copilot-instructions.md
   └─ ISSUE_TEMPLATE/  PULL_REQUEST_TEMPLATE.md  CODEOWNERS  dependabot.yml
```

## Phụ lục B. Hợp đồng IPC

Quy ước: dùng `serde` với tên trường camelCase; mọi lệnh trả `Result`, lỗi có mã. Đổi lệnh hoặc kiểu dữ liệu phải cập nhật phụ lục này.

```text
ScanOptions    { roots: [String], mode: Content|Name|Folder, filter: ScanFilter, io: Auto|Hdd|Ssd, verifyBytes: bool }
ScanFilter     { excludeDirs, excludeGlobs, minSize, maxSize, modifiedFrom, modifiedTo, kinds: [FileKind], includeHidden, maxDepth }
ScanProgress   { scanId, phase: Enumerate|SizeGroup|QuickFilter|Compare|Done|Paused|Error,
                 filesSeen, bytesSeen, candidates, comparedBytes, elapsedMs, errors }
Summary        { filesScanned, bytesScanned, duplicateGroups, duplicateFiles, reclaimableBytes,
                 byKind: [KindStat], topDirs: [DirStat], skipped }
GroupFilter    { kind, dir, minSize, text }          GroupSort { ReclaimableDesc | CountDesc | SizeDesc | Name }
GroupPage      { total, groups: [DuplicateGroup] }
DuplicateGroup { id, hash, size, fileCount, reclaimableBytes, verified, files: [FileEntry] }
FileEntry      { id, path, mtime, protected, signatureKind }
FolderNode     { name, path, files, bytes, duplicateFiles, duplicateBytes, hasChildren }
PlanRequest    { mode: Manual|Rule|Folder, deleteFileIds, rule: { keep, preferredDirs },
                 folder: { target, direction: DeleteInTarget|KeepInTarget }, action: Recycle|Permanent|Quarantine }
CleanupPlan    { planId, items: [ { fileId, path, keepFileId } ], totalFiles, reclaimableBytes, warnings }
ExecutionResult{ executed, failed: [ { path, code, message } ], reclaimedBytes, logId }
RenameRequest  { path, newName }
RenamePlan     { planId, items: [ { fileId, path, targetPath, size, modifiedNs, fileIdentity } ] }
rename_preview({ requests: [RenameRequest] }) -> RenamePlan
rename_apply({ plan: RenamePlan }) -> { executed, failed: [ { path, error } ] }
ExternalTool   { name, executable, arguments: [String] }
run_external_tool({ toolName, paths: [String] }) -> startedProcessCount
AppSettings.externalTools: [ExternalTool]; each argument is passed separately, {path} is replaced per selected file.

PlanViolation: SR01_LAST_COPY | SR04_STALE_FILE | SR05_NOT_VERIFIED | SR06_SYSTEM_PATH
             | SR08_PROTECTED | SR11_NAME_ONLY | NO_RECYCLE_BIN
Lỗi file: LOCKED | ACCESS_DENIED | NOT_FOUND
```

## Phụ lục C. Mẫu AGENTS.md (rút gọn)

```text
# DupCleaner — hướng dẫn cho AI agent
Nền tảng: Rust stable + Tauri v2, Windows x64. Giao diện trong web/ bằng HTML, CSS, JS thuần (ES modules), không bundler, không CDN.
Build: cargo build --workspace
Test:  cargo test --workspace   (crate dupcleaner-core phải test được trên Linux)
Lint:  cargo fmt --check và cargo clippy --workspace -- -D warnings

Quy tắc bắt buộc:
- Mọi thao tác xóa hoặc đổi tên file người dùng đi qua dupcleaner-core::actions; tuân thủ SR-01 đến SR-12 trong SPEC.md.
- Mặc định Thùng rác (crate trash); không dùng std::fs::remove_file cho file người dùng.
- dupcleaner-core không phụ thuộc Tauri. Mã riêng Windows nằm sau cfg(windows) và có trait để test giả.
- Không thêm crate hoặc gói npm ngoài SPEC.md mục 2.1 (hỏi trước).
- Không mở cổng mạng, không bật plugin http hoặc shell, giữ CSP chặt.
- JavaScript chỉ hiển thị và phân trang; việc nặng chạy ở Rust.
- Kéo thả trong giao diện dùng Pointer Events, không dùng HTML5 drag-and-drop.
- Chuỗi giao diện chỉ nằm trong web/i18n/*.json.
- Thay đổi hiệu năng phải kèm kết quả benchmark. Đổi lệnh IPC phải cập nhật SPEC.md Phụ lục B.
```

## Phụ lục D. Mẫu issue giao cho agent

```text
Tiêu đề: [core] Bỏ qua junction khi liệt kê
Mục tiêu: bộ liệt kê không đi vào reparse point (symlink, junction), theo SR-06.
Tiêu chí nghiệm thu: test tích hợp với thư mục có junction trỏ vòng; không lặp vô hạn; có dòng log khi bỏ qua.
File liên quan: crates/dupcleaner-core/src/scan/
Cách kiểm tra: cargo test -p dupcleaner-core scan
Không làm: không đổi lệnh IPC, không thêm crate mới.
```

## Phụ lục E. Prompt dựng khung M0 (giao cho Claude Code)

```text
Đọc SPEC.md (mục 2, 5, 6, 7, Phụ lục A, B, C) và AGENTS.md.
Nhiệm vụ: dựng khung M0 theo Phụ lục A: workspace Rust gồm crates/dupcleaner-core, src-tauri (Tauri v2), web/ (HTML, CSS, JS thuần), tools/gendata.
Chưa viết scan, hash, verify, actions. Cửa sổ có theme sáng và tối, chuỗi tiếng Việt từ web/i18n/vi.json,
chân thanh bên hiện Developed by GiangNV và số phiên bản, bật kéo thả gốc và hiện đường dẫn được thả vào,
hộp thoại chọn thư mục, dữ liệu WebView2 đặt trong data/.
Viết ci.yml (job Linux cho core, job Windows build exe không installer và tải artifact).
Viết prototype đo trong tools/gendata theo cổng G1 đến G8 và ghi kết quả vào docs/m0-report.md.
Không thêm crate ngoài mục 2.1. Không viết mã xóa file.
Cuối cùng chạy cargo test và cargo build, báo kết quả.
```

## Tham chiếu

- Tauri v2, sự kiện kéo thả: https://v2.tauri.app/reference/javascript/api/namespacewebview/
- GitHub, Copilot coding agent trên Windows: https://github.blog/changelog/2026-02-18-use-copilot-coding-agent-with-windows-projects
- GitHub Docs, file hướng dẫn cho Copilot coding agent: https://docs.github.com/en/copilot/tutorials/cloud-agent/get-the-best-results
- GitHub Docs, tính phút Actions: https://docs.github.com/en/billing/concepts/product-billing/github-actions
- Claude Code GitHub Actions: https://code.claude.com/docs/en/github-actions
