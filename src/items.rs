use super::*;
use sha1::{Digest, Sha1};

fn zip_bytes(p: &Path, name: &str) -> Option<Vec<u8>> {
    let mut a = zip::ZipArchive::new(fs::File::open(p).ok()?).ok()?;
    let mut b = vec![];
    a.by_name(name).ok()?.read_to_end(&mut b).ok()?;
    Some(b)
}
fn read(p: &Path, name: &str) -> Option<Vec<u8>> {
    if p.is_dir() { fs::read(p.join(name)).ok() } else { zip_bytes(p, name) }
}
fn meta(p: &Path, name: &str) -> Value {
    read(p, name).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}
fn title(p: &Path) -> String {
    let level = fs::read_to_string(p.join("levelname.txt")).ok();
    let pack = meta(p, "manifest.json")["header"]["name"].as_str().filter(|n| *n != "pack.name").map(String::from);
    let fabric = meta(p, "fabric.mod.json")["name"].as_str().map(String::from);
    level.or(pack).or(fabric).unwrap_or_else(|| p.file_name().unwrap_or_default().to_string_lossy().into_owned())
}
fn date(p: &Path) -> String {
    let t = fs::metadata(p).and_then(|m| m.created().or(m.modified())).ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64);
    // UNIX日数を年月日に変換 (日本時間)
    let z = (t + 32400) / 86400 + 719468;
    let (era, doe) = (z / 146097, z % 146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{}-{:02}-{:02}", yoe + era * 400 + i64::from(m <= 2), m, doy - (153 * mp + 2) / 5 + 1)
}
fn off_dir(dir: &Path) -> PathBuf { PathBuf::from(format!("{}_disabled", dir.display())) }

// BEのパックを展開し、種類に応じた場所へ置く。サーバーはワールドにも登録する
fn add_packs(src: &Path, root: &Path, world: Option<&Path>) -> R<()> {
    let tmp = root.join(format!("_tmp_{}", src.file_stem().unwrap_or_default().to_string_lossy()));
    zip::ZipArchive::new(fs::File::open(src)?)?.extract(&tmp)?;
    let mut stack = vec![tmp.clone()];
    while let Some(d) = stack.pop() {
        if d.join("manifest.json").exists() {
            let m = meta(&d, "manifest.json");
            let kind = if list(&m["modules"]).iter().any(|x| x["type"] == "resources") { "resource" } else { "behavior" };
            let id = text(&m["header"]["uuid"]);
            let dest = root.join(format!("{kind}_packs")).join(&id);
            if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit() || c == '-') || dest.exists() { continue; }
            fs::create_dir_all(dest.parent().ok_or("保存先不正")?)?;
            fs::rename(&d, dest)?;
            if let Some(w) = world {
                let f = w.join(format!("world_{kind}_packs.json"));
                let mut v: Vec<Value> = fs::read(&f).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
                v.push(serde_json::json!({"pack_id": id, "version": m["header"]["version"]}));
                fs::create_dir_all(w)?;
                fs::write(f, serde_json::to_string_pretty(&v)?)?;
            }
            continue;
        }
        for e in fs::read_dir(&d)? {
            let p = e?.path();
            if p.is_dir() { stack.push(p); }
            else if p.extension().is_some_and(|x| x == "mcpack") { add_packs(&p, root, world)?; }
        }
    }
    let _ = fs::remove_dir_all(tmp);
    Ok(())
}

fn update(file: &Path, mc: &str, loader: &str) -> R<String> {
    let hash: String = Sha1::digest(fs::read(file)?).iter().map(|b| format!("{b:02x}")).collect();
    let v: Value = ureq::post(&format!("https://api.modrinth.com/v2/version_file/{hash}/update?algorithm=sha1"))
        .set("User-Agent", UA).send_json(serde_json::json!({"loaders": [loader], "game_versions": [mc]}))?.into_json()?;
    let f = list(&v["files"]).iter().find(|f| f["primary"] == true).or(list(&v["files"]).first()).ok_or("更新情報なし")?;
    if f["hashes"]["sha1"] == hash.as_str() { return Ok("最新版です".into()); }
    let dest = file.with_file_name(text(&f["filename"]));
    download(&text(&f["url"]), &dest)?;
    if dest != file { fs::remove_file(file)?; }
    Ok(format!("更新: {}", text(&f["filename"])))
}

fn toggle(p: &Path, dir: &Path) -> std::io::Result<()> {
    let n = p.file_name().unwrap_or_default().to_string_lossy();
    let parent = p.parent().unwrap_or(dir);
    if let Some(s) = n.strip_suffix(".disabled") { return fs::rename(p, parent.join(s)); }
    if n.ends_with(".jar") { return fs::rename(p, parent.join(format!("{n}.disabled"))); }
    let d = if parent == dir { off_dir(dir) } else { dir.to_path_buf() };
    fs::create_dir_all(&d)?;
    fs::rename(p, d.join(n.as_ref()))
}
fn trash(p: &Path, dir: &Path) -> std::io::Result<()> {
    let t = dir.with_file_name("_trash");
    fs::create_dir_all(&t)?;
    let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
    fs::rename(p, t.join(format!("{now}_{}", p.file_name().unwrap_or_default().to_string_lossy())))
}

impl App {
    fn icon(&mut self, ctx: &egui::Context, p: &Path) -> Option<egui::TextureHandle> {
        self.cache.entry(p.into()).or_insert_with(|| {
            let inner = meta(p, "fabric.mod.json")["icon"].as_str().map(String::from);
            let bytes = ["world_icon.jpeg", "pack_icon.png", "pack.png"].iter().map(|s| s.to_string())
                .chain(inner).find_map(|n| read(p, &n))?;
            let img = image::load_from_memory(&bytes).ok()?.thumbnail(64, 64).to_rgba8();
            let size = [img.width() as usize, img.height() as usize];
            Some(ctx.load_texture(p.to_string_lossy(), egui::ColorImage::from_rgba_unmultiplied(size, &img), Default::default()))
        }).clone()
    }

    pub fn items(&mut self, ui: &mut egui::Ui, dir: PathBuf) {
        ui.horizontal(|ui| {
            if ui.button("ファイルをインポート").clicked() {
                for f in rfd::FileDialog::new().pick_files().unwrap_or_default() {
                    let ext = f.extension().unwrap_or_default().to_string_lossy().to_lowercase();
                    let r: R<()> = (|| {
                        fs::create_dir_all(&dir)?;
                        let root = dir.parent().ok_or("保存先不正")?;
                        if ext == "mcpack" || ext == "mcaddon" {
                            let world = root.join("server.properties").exists().then(|| {
                                let p = fs::read_to_string(root.join("server.properties")).unwrap_or_default();
                                let level = p.lines().find_map(|l| l.strip_prefix("level-name=")).unwrap_or("Bedrock level");
                                root.join("worlds").join(level.trim())
                            });
                            add_packs(&f, root, world.as_deref())?;
                        } else if ext == "mcworld" {
                            zip::ZipArchive::new(fs::File::open(&f)?)?.extract(dir.join(f.file_stem().ok_or("名前なし")?))?;
                        } else {
                            fs::copy(&f, dir.join(f.file_name().ok_or("名前なし")?))?;
                        }
                        Ok(())
                    })();
                    self.log.push(match r { Ok(()) => format!("取り込み: {}", f.display()), Err(e) => format!("エラー: {e}") });
                }
                self.cache.clear();
            }
            if ui.button("フォルダを開く").clicked() { let _ = open::that(&dir); }
            let chosen: Vec<PathBuf> = self.marked.iter().filter(|p| p.exists() && (p.parent() == Some(dir.as_path()) || p.parent() == Some(off_dir(&dir).as_path()))).cloned().collect();
            let flip = ui.add_enabled(!chosen.is_empty(), egui::Button::new("選択を有効/無効")).clicked();
            let del = ui.add_enabled(!chosen.is_empty(), egui::Button::new(format!("選択を削除({})", chosen.len()))).clicked();
            if flip || del {
                for p in &chosen {
                    if let Err(e) = if del { trash(p, &dir) } else { toggle(p, &dir) } { self.log.push(e.to_string()); }
                }
                self.marked.clear();
            }
        });
        for (folder, on) in [(dir.clone(), true), (off_dir(&dir), false)] {
            for n in names(&folder) {
                let p = folder.join(&n);
                let on = on && !n.ends_with(".disabled");
                let (icon, name) = (self.icon(ui.ctx(), &p), title(&p));
                ui.horizontal(|ui| {
                    let mut c = self.marked.contains(&p);
                    if ui.checkbox(&mut c, "").changed() && !self.marked.remove(&p) { self.marked.insert(p.clone()); }
                    match &icon { Some(t) => { ui.image((t.id(), egui::vec2(32.0, 32.0))); } None => { ui.add_space(40.0); } }
                    let label = format!("{name}  [{}]{}", date(&p), if on { "" } else { " (無効)" });
                    if ui.selectable_label(self.picked == p, label).clicked() { self.picked = p.clone(); }
                });
                if self.picked != p { continue; }
                ui.indent("detail", |ui| {
                    let desc = meta(&p, "manifest.json")["header"]["description"].as_str().map(String::from)
                        .or_else(|| meta(&p, "fabric.mod.json")["description"].as_str().map(String::from));
                    ui.label(format!("{n}\n{}", desc.unwrap_or_default()));
                    ui.horizontal(|ui| {
                        let mut r: std::io::Result<()> = Ok(());
                        if ui.button(if on { "無効化" } else { "有効化" }).clicked() { r = toggle(&p, &dir); }
                        if ui.button("削除(退避)").clicked() { r = trash(&p, &dir); }
                        if on && dir.ends_with("resourcepacks") && ui.button("適用(ゲーム終了中に)").clicked() {
                            let game = dir.parent().unwrap_or(&dir);
                            self.log.push(apply_pack(game, &n).unwrap_or_else(|e| e.to_string()));
                        }
                        if n.ends_with(".jar") && ui.button("アップデート").clicked() {
                            let (f, mc, l) = (p.clone(), self.mc.clone(), self.java_loader);
                            self.bg(move || Ok(Msg::Log(update(&f, &mc, l)?)));
                        }
                        if let Err(e) = r { self.log.push(e.to_string()); }
                    });
                });
            }
        }
    }
}
