#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use eframe::egui::{self, Color32, RichText};
use serde_json::Value;
use std::{collections::HashMap, fs, io::*, path::*, process::*, sync::mpsc::*, thread};

mod items;
mod ui;

type R<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const UA: &str = "mclauncher/0.1 (personal tool)";

enum Msg { Log(String), Versions(Vec<String>), Hits(Vec<(String, String)>) }

fn get(url: &str) -> R<ureq::Response> { Ok(ureq::get(url).set("User-Agent", UA).call()?) }
fn json(url: &str) -> R<Value> { Ok(get(url)?.into_json()?) }
fn text(v: &Value) -> String { v.as_str().unwrap_or_default().to_string() }
fn list(v: &Value) -> &[Value] { v.as_array().map_or(&[], |a| a) }

fn download(url: &str, dest: &Path) -> R<()> {
    let tmp = dest.with_extension("part");
    copy(&mut get(url)?.into_reader(), &mut fs::File::create(&tmp)?)?;
    Ok(fs::rename(tmp, dest)?)
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir).into_iter().flatten().flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

fn versions() -> R<Vec<String>> {
    let m = json("https://launchermeta.mojang.com/mc/game/version_manifest_v2.json")?;
    Ok(list(&m["versions"]).iter().filter(|v| v["type"] == "release").map(|v| text(&v["id"])).collect())
}

fn server_url(loader: &str, mc: &str) -> R<String> {
    Ok(match loader {
        "Paper" => text(&json(&format!("https://fill.papermc.io/v3/projects/paper/versions/{mc}/builds/latest"))?["downloads"]["server:default"]["url"]),
        "Purpur" => format!("https://api.purpurmc.org/v2/purpur/{mc}/latest/download"),
        "Bedrock" => {
            if !mc.is_empty() { return Ok(format!("https://www.minecraft.net/bedrockdedicatedserver/bin-win/bedrock-server-{mc}.zip")); }
            let v = json("https://net-secondary.web.minecraft-services.net/api/v1.0/download/links")?;
            list(&v["result"]["links"]).iter().find(|l| l["downloadType"] == "serverBedrockWindows")
                .map(|l| text(&l["downloadUrl"])).ok_or("BDSのリンクなし")?
        }
        "Forge" => { let v = loader_version("forge", mc)?; format!("https://maven.minecraftforge.net/net/minecraftforge/forge/{mc}-{v}/forge-{mc}-{v}-installer.jar") }
        "NeoForge" => { let v = loader_version("neoforge", mc)?; format!("https://maven.neoforged.net/releases/net/neoforged/neoforge/{v}/neoforge-{v}-installer.jar") }
        "Pumpkin" => {
            let v = json("https://api.github.com/repos/Pumpkin-MC/Pumpkin/releases")?;
            list(&v).iter().flat_map(|r| list(&r["assets"])).find(|a| text(&a["name"]).ends_with("X64-Windows.exe"))
                .map(|a| text(&a["browser_download_url"])).ok_or("PumpkinのWindows版なし")?
        }
        "Fabric" => {
            let stable = |k: &str| -> R<String> {
                let v = json(&format!("https://meta.fabricmc.net/v2/versions/{k}"))?;
                Ok(list(&v).iter().find(|x| x["stable"] == true).map(|x| text(&x["version"])).ok_or("安定版なし")?)
            };
            format!("https://meta.fabricmc.net/v2/versions/loader/{mc}/{}/{}/server/jar", stable("loader")?, stable("installer")?)
        }
        _ => {
            let m = json("https://launchermeta.mojang.com/mc/game/version_manifest_v2.json")?;
            let v = list(&m["versions"]).iter().find(|v| v["id"] == mc).ok_or("版が不明")?;
            text(&json(&text(&v["url"]))?["downloads"]["server"]["url"])
        }
    })
}

const LAUNCHERS: [&str; 4] = ["Prism", "CurseForge", "Modrinth", "ATLauncher"];
const LOADERS: [&str; 4] = ["vanilla", "fabric", "forge", "neoforge"];

fn modrinth_search(q: &str, mc: &str, kind: &str, loader: &str) -> R<Vec<(String, String)>> {
    let cat = if kind == "mod" && loader != "vanilla" { format!(r#",["categories:{loader}"]"#) } else { String::new() };
    let facets = format!(r#"[["project_type:{kind}"],["versions:{mc}"]{cat}]"#);
    let v: Value = ureq::get("https://api.modrinth.com/v2/search").set("User-Agent", UA)
        .query("query", q).query("facets", &facets).call()?.into_json()?;
    Ok(list(&v["hits"]).iter().map(|h| (text(&h["project_id"]), text(&h["title"]))).collect())
}

// 必須の依存Modもまとめて導入する
fn modrinth_install(id: &str, mc: &str, loader: &str, dir: &Path, seen: &mut Vec<String>) -> R<()> {
    if seen.iter().any(|s| s == id) { return Ok(()); }
    seen.push(id.into());
    let mut req = ureq::get(&format!("https://api.modrinth.com/v2/project/{id}/version")).set("User-Agent", UA)
        .query("game_versions", &format!(r#"["{mc}"]"#));
    if !loader.is_empty() { req = req.query("loaders", &format!(r#"["{loader}"]"#)); }
    let v: Value = req.call()?.into_json()?;
    let files = list(&v[0]["files"]);
    let f = files.iter().find(|f| f["primary"] == true).or(files.first()).ok_or("対応ファイルなし")?;
    fs::create_dir_all(dir)?;
    download(&text(&f["url"]), &dir.join(text(&f["filename"])))?;
    for d in list(&v[0]["dependencies"]) {
        if d["dependency_type"] == "required" && d["project_id"].is_string() {
            modrinth_install(&text(&d["project_id"]), mc, loader, dir, seen)?;
        }
    }
    Ok(())
}

fn loader_version(loader: &str, mc: &str) -> R<String> {
    let found = match loader {
        "fabric" => list(&json("https://meta.fabricmc.net/v2/versions/loader")?).iter()
            .find(|x| x["stable"] == true).map(|x| text(&x["version"])),
        "forge" => {
            let p = json("https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json")?;
            ["recommended", "latest"].iter().find_map(|k| p["promos"][format!("{mc}-{k}")].as_str().map(String::from))
        }
        _ => {
            let v = json("https://maven.neoforged.net/api/maven/versions/releases/net/neoforged/neoforge")?;
            let mut p: Vec<&str> = mc.split('.').collect();
            if p.len() == 2 { p.push("0"); }
            if p[0] == "1" { p.remove(0); }
            let prefix = format!("{}.", p.join("."));
            let c: Vec<String> = list(&v["versions"]).iter().map(text).filter(|x| x.starts_with(&prefix)).collect();
            c.iter().rev().find(|x| !x.contains('-')).or(c.last()).cloned()
        }
    };
    Ok(found.ok_or("このバージョンに対応するローダーがありません")?)
}

fn create_prism(dir: &Path, name: &str, mc: &str, loader: &str) -> R<()> {
    if dir.exists() { return Err("同名のインスタンスがあります".into()); }
    let mut parts = vec![serde_json::json!({"uid": "net.minecraft", "version": mc, "important": true})];
    if loader != "vanilla" {
        let uid = match loader { "fabric" => "net.fabricmc.fabric-loader", "forge" => "net.minecraftforge", _ => "net.neoforged" };
        if loader == "fabric" { parts.push(serde_json::json!({"uid": "net.fabricmc.intermediary", "version": mc})); }
        parts.push(serde_json::json!({"uid": uid, "version": loader_version(loader, mc)?}));
    }
    fs::create_dir_all(dir.join(".minecraft/mods"))?;
    fs::write(dir.join("mmc-pack.json"), serde_json::to_string_pretty(&serde_json::json!({"formatVersion": 1, "components": parts}))?)?;
    fs::write(dir.join("instance.cfg"), format!("[General]\nInstanceType=OneSix\nname={name}\n"))?;
    Ok(())
}

fn find_args(d: &Path) -> Option<PathBuf> {
    fs::read_dir(d).ok()?.flatten().find_map(|e| {
        let p = e.path();
        if p.is_dir() { find_args(&p) } else { (e.file_name() == "win_args.txt").then_some(p) }
    })
}

fn zip_dir(src: &Path, dest: &Path) -> R<()> {
    fn walk(z: &mut zip::ZipWriter<fs::File>, root: &Path, d: &Path) -> R<()> {
        for e in fs::read_dir(d)? {
            let p = e?.path();
            if p.is_dir() { walk(z, root, &p)?; }
            else if p.file_name() != Some("session.lock".as_ref()) {
                z.start_file(p.strip_prefix(root)?.to_string_lossy().replace('\\', "/"), zip::write::SimpleFileOptions::default())?;
                copy(&mut fs::File::open(&p)?, z)?;
            }
        }
        Ok(())
    }
    fs::create_dir_all(dest.parent().ok_or("保存先不正")?)?;
    let mut z = zip::ZipWriter::new(fs::File::create(dest)?);
    walk(&mut z, src, src)?;
    z.finish()?;
    Ok(())
}

// ゲームを起動せず options.txt を書き換えてリソースパックを適用
fn apply_pack(game: &Path, pack: &str) -> R<String> {
    let path = game.join("options.txt");
    let old = fs::read_to_string(&path)?;
    fs::write(game.join("options.txt.bak"), &old)?;
    let entry = format!("file/{pack}");
    let mut packs: Vec<String> = old.lines().find_map(|l| l.strip_prefix("resourcePacks:"))
        .and_then(|s| serde_json::from_str(s).ok()).unwrap_or_else(|| vec!["vanilla".into()]);
    packs.retain(|p| p != &entry);
    packs.push(entry);
    let mut lines: Vec<String> = old.lines().filter(|l| !l.starts_with("resourcePacks:")).map(Into::into).collect();
    lines.push(format!("resourcePacks:{}", serde_json::to_string(&packs)?));
    fs::write(path, lines.join("\n") + "\n")?;
    Ok(format!("適用しました: {pack}"))
}

#[derive(PartialEq, Clone, Copy)]
enum Page { Java, Bedrock, JServer, BServer }

struct App {
    page: Page, tx: Sender<Msg>, rx: Receiver<Msg>, ctx: egui::Context,
    log: Vec<String>, versions: Vec<String>, hits: Vec<(String, String)>,
    running: HashMap<String, Child>, selected: String,
    name: String, loader: &'static str, mc: String, eula: bool, cmd: String, query: String,
    instance: String, new_instance: String, java_loader: &'static str, launcher: usize, tab: &'static str, marked: std::collections::HashSet<PathBuf>, kind: &'static str, picked: PathBuf, be_inst: String, old_ver: String,
    cache: HashMap<PathBuf, Option<egui::TextureHandle>>,
    exes: HashMap<usize, PathBuf>, dirs: HashMap<usize, PathBuf>,
}

impl App {
    fn bg(&self, f: impl FnOnce() -> R<Msg> + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        thread::spawn(move || {
            let _ = tx.send(f().unwrap_or_else(|e| Msg::Log(format!("エラー: {e}"))));
            ctx.request_repaint();
        });
    }

    fn pipe(&self, r: impl Read + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        thread::spawn(move || for l in BufReader::new(r).split(b'\n').map_while(|l| l.ok()) {
            let _ = tx.send(Msg::Log(String::from_utf8_lossy(&l).into_owned()));
            ctx.request_repaint();
        });
    }

    fn start(&mut self) -> R<()> {
        let name = self.selected.clone();
        if let Some(c) = self.running.get_mut(&name) {
            if c.try_wait()?.is_none() { return Ok(()); }
        }
        let dir = Path::new("servers").join(&name);
        let mut cmd = if dir.join("bedrock_server.exe").exists() {
            Command::new(fs::canonicalize(dir.join("bedrock_server.exe"))?)
        } else if dir.join("pumpkin.exe").exists() {
            Command::new(fs::canonicalize(dir.join("pumpkin.exe"))?)
        } else {
            let mut j = Command::new("java");
            j.arg("-Xmx2048M");
            // Forge / NeoForge は引数ファイル(旧Forgeはjar)から起動する
            if let Some(a) = find_args(&dir.join("libraries")) {
                j.arg(format!("@{}", a.strip_prefix(&dir)?.display()));
            } else {
                let old = names(&dir).into_iter().find(|n| n.starts_with("forge-") && n.ends_with(".jar"));
                j.args(["-jar", old.as_deref().unwrap_or("server.jar")]);
            }
            j.arg("nogui");
            j
        };
        let mut c = cmd.current_dir(&dir)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        if let Some(o) = c.stdout.take() { self.pipe(o); }
        if let Some(e) = c.stderr.take() { self.pipe(e); }
        self.running.insert(name, c);
        Ok(())
    }

    fn send(&mut self, s: &str) {
        if let Some(i) = self.running.get_mut(&self.selected).and_then(|c| c.stdin.as_mut()) {
            let _ = writeln!(i, "{s}");
        }
    }

    fn version_box(&mut self, ui: &mut egui::Ui) {
        egui::ComboBox::from_label("バージョン(旧版も選択可)").selected_text(&self.mc).show_ui(ui, |ui| {
            for v in &self.versions { ui.selectable_value(&mut self.mc, v.clone(), v); }
        });
    }

    fn server_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("名前");
            ui.text_edit_singleline(&mut self.name);
            for l in ["Vanilla", "Paper", "Purpur", "Fabric", "Forge", "NeoForge", "Pumpkin", "Bedrock"] {
                if (l == "Bedrock") == (self.page == Page::BServer) { ui.selectable_value(&mut self.loader, l, l); }
            }
            if self.page == Page::BServer { self.loader = "Bedrock"; } else if self.loader == "Bedrock" { self.loader = "Paper"; }
        });
        if self.loader == "Bedrock" {
            ui.label("BDSの版(空欄は最新。旧版は 1.21.100.7 の形式)");
            ui.text_edit_singleline(&mut self.old_ver);
        } else { self.version_box(ui); }
        ui.checkbox(&mut self.eula, "Minecraft EULAに同意する");
        let valid = !self.name.is_empty() && self.name.chars().all(|c| c.is_alphanumeric() || "-_ ".contains(c));
        if ui.add_enabled(self.eula && valid && !self.mc.is_empty(), egui::Button::new("作成してダウンロード")).clicked() {
            let (dir, l, mc) = (Path::new("servers").join(&self.name), self.loader, if self.loader == "Bedrock" { self.old_ver.trim().to_string() } else { self.mc.clone() });
            self.bg(move || {
                if dir.exists() { return Err("同名のサーバーがあります".into()); }
                let url = server_url(l, &mc)?;
                fs::create_dir_all(&dir)?;
                if l == "Bedrock" {
                    let z = dir.join("bds.zip");
                    download(&url, &z)?;
                    zip::ZipArchive::new(fs::File::open(&z)?)?.extract(&dir)?;
                    fs::remove_file(z)?;
                } else if l == "Pumpkin" {
                    download(&url, &dir.join("pumpkin.exe"))?;
                } else if l == "Forge" || l == "NeoForge" {
                    download(&url, &dir.join("installer.jar"))?;
                    if !Command::new("java").args(["-jar", "installer.jar", "--installServer"]).current_dir(&dir).status()?.success() {
                        return Err("インストーラーが失敗しました".into());
                    }
                } else {
                    download(&url, &dir.join("server.jar"))?;
                }
                fs::write(dir.join("eula.txt"), "eula=true\n")?;
                fs::write(dir.join("loader.txt"), l)?;
                Ok(Msg::Log("サーバーを作成しました".into()))
            });
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            for s in names(Path::new("servers")) { ui.selectable_value(&mut self.selected, s.clone(), s); }
        });
        ui.horizontal(|ui| {
            if ui.button("▶ 起動").clicked() && !self.selected.is_empty() {
                if let Err(e) = self.start() { self.log.push(format!("起動失敗: {e}")); }
            }
            if ui.button("■ 停止").clicked() { self.send("stop"); }
            let r = ui.text_edit_singleline(&mut self.cmd);
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let c = std::mem::take(&mut self.cmd);
                self.send(&c);
            }
        });
    }

    fn instances_dir(&self) -> PathBuf {
        if let Some(d) = self.dirs.get(&self.launcher) { return d.clone(); }
        let base = dirs::config_dir().unwrap_or_default();
        match self.launcher {
            0 => base.join("PrismLauncher/instances"),
            1 => dirs::home_dir().unwrap_or_default().join("curseforge/minecraft/Instances"),
            2 => base.join("ModrinthApp/profiles"),
            _ => base.join("ATLauncher/instances"),
        }
    }

    fn open_launcher(&mut self) {
        let n = self.launcher;
        if !self.exes.get(&n).is_some_and(|p| p.exists()) {
            let title = format!("{} の実行ファイルを選択", LAUNCHERS[n]);
            match rfd::FileDialog::new().set_title(title).pick_file() {
                Some(f) => { self.exes.insert(n, f); }
                None => return,
            }
        }
        let mut c = Command::new(&self.exes[&n]);
        if !self.instance.is_empty() {
            if n == 0 { c.args(["--launch", &self.instance]); }
            if n == 3 {
                let cfg = fs::read_to_string(self.instances_dir().join(&self.instance).join("instance.json")).unwrap_or_default();
                let v: Value = serde_json::from_str(&cfg).unwrap_or_default();
                c.args(["--launch", v["launcher"]["name"].as_str().unwrap_or(&self.instance)]);
            }
        }
        if let Err(e) = c.spawn() { self.log.push(format!("起動失敗: {e}")); }
    }

    fn game_dir(&self) -> PathBuf {
        if self.page == Page::JServer { return self.server_dir(); }
        if self.instance.is_empty() { return dirs::config_dir().unwrap_or_default().join(".minecraft"); }
        let d = self.instances_dir().join(&self.instance);
        match self.launcher {
            0 if d.join("minecraft").exists() => d.join("minecraft"),
            0 => d.join(".minecraft"),
            _ => d,
        }
    }

    fn backup_list(&mut self, ui: &mut egui::Ui, saves: PathBuf) {
        self.items(ui, saves.clone());
        for w in names(&saves) {
            if ui.button(format!("{w} をバックアップ")).clicked() {
                let src = saves.join(&w);
                let t = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
                let dest = Path::new("backups").join(format!("{w}_{t}.zip"));
                self.bg(move || { zip_dir(&src, &dest)?; Ok(Msg::Log(format!("保存: {}", dest.display()))) });
            }
        }
    }

    fn java_page(&mut self, ui: &mut egui::Ui, sub: usize) {
        let game = self.game_dir();
        match sub {
            0 => self.items(ui, game.join("mods")),
            1 => self.items(ui, game.join("resourcepacks")),
            2 => { ui.label("適用はゲーム内のシェーダー設定で行います"); self.items(ui, game.join("shaderpacks")); }
            3 => {
                self.version_box(ui);
                ui.horizontal(|ui| { for l in LOADERS { ui.selectable_value(&mut self.java_loader, l, l); } });
                ui.horizontal(|ui| {
                    for (k, t) in [("mod", "Mod"), ("resourcepack", "リソースパック"), ("shader", "シェーダー")] {
                        if ui.selectable_value(&mut self.kind, k, t).changed() { self.hits.clear(); }
                    }
                });
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut self.query);
                    if ui.button("Modrinthで検索").clicked() {
                        let (q, mc, k, l) = (self.query.clone(), self.mc.clone(), self.kind, self.java_loader);
                        self.bg(move || Ok(Msg::Hits(modrinth_search(&q, &mc, k, l)?)));
                    }
                    if ui.button("CurseForgeを開く").clicked() { self.browse("https://www.curseforge.com/minecraft"); }
                });
                for (id, title) in self.hits.iter().take(10) {
                    if ui.button(format!("⬇ {title}")).clicked() {
                        let (sub, l) = match self.kind { "mod" => ("mods", self.java_loader), "shader" => ("shaderpacks", ""), _ => ("resourcepacks", "") };
                        let (id, t, mc, dir) = (id.clone(), title.clone(), self.mc.clone(), game.join(sub));
                        self.bg(move || { modrinth_install(&id, &mc, l, &dir, &mut vec![])?; Ok(Msg::Log(format!("導入: {t}"))) });
                    }
                }
            }
            _ => {
        ui.horizontal(|ui| {
            for (i, l) in LAUNCHERS.iter().enumerate() {
                if ui.selectable_value(&mut self.launcher, i, *l).changed() { self.instance.clear(); }
            }
            if ui.button("インスタンスの場所を指定").clicked() {
                if let Some(d) = rfd::FileDialog::new().pick_folder() { self.dirs.insert(self.launcher, d); }
            }
        });
        let root = self.instances_dir();
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.instance, String::new(), "未選択(.minecraft)");
            for n in names(&root) {
                if !root.join(&n).is_dir() || n.starts_with(['.', '_']) { continue; }
                if ui.selectable_value(&mut self.instance, n.clone(), &n).changed() && self.launcher == 0 {
                    // Prismの構成から版とローダーを合わせる
                    let cfg = fs::read_to_string(root.join(&n).join("mmc-pack.json")).unwrap_or_default();
                    let v: Value = serde_json::from_str(&cfg).unwrap_or_default();
                    self.java_loader = "vanilla";
                    for c in list(&v["components"]) {
                        match c["uid"].as_str() {
                            Some("net.minecraft") => self.mc = text(&c["version"]),
                            Some("net.fabricmc.fabric-loader") => self.java_loader = "fabric",
                            Some("net.minecraftforge") => self.java_loader = "forge",
                            Some("net.neoforged") => self.java_loader = "neoforge",
                            _ => {}
                        }
                    }
                }
            }
        });
                let root = self.instances_dir();
                self.version_box(ui);
                ui.horizontal(|ui| { for l in LOADERS { ui.selectable_value(&mut self.java_loader, l, l); } });
        if self.launcher == 0 {
            ui.horizontal(|ui| {
                ui.text_edit_singleline(&mut self.new_instance);
                let n = self.new_instance.clone();
                let ok = !n.trim().is_empty() && !n.starts_with(['.', '_']) && n.chars().all(|c| c.is_alphanumeric() || "-_. ".contains(c));
                if ui.add_enabled(ok && !self.mc.is_empty(), egui::Button::new("Prismインスタンス作成")).clicked() {
                    let (dir, mc, l) = (root.join(&n), self.mc.clone(), self.java_loader);
                    self.bg(move || { create_prism(&dir, &n, &mc, l)?; Ok(Msg::Log(format!("作成: {n}"))) });
                }
            });
        }
                ui.collapsing("ワールド", |ui| self.backup_list(ui, game.join("saves")));
            }
        }
    }

    fn browse(&mut self, url: &str) {
        if let Err(e) = std::env::current_exe().and_then(|x| Command::new(x).args(["--web", url]).spawn()) {
            self.log.push(format!("ブラウザ起動失敗: {e}"));
        }
    }

    fn bedrock_page(&mut self, ui: &mut egui::Ui, sub: usize) {
        let gdk = dirs::config_dir().unwrap_or_default().join("Minecraft Bedrock/Users");
        let uwp = dirs::data_local_dir().unwrap_or_default().join("Packages/Microsoft.MinecraftUWP_8wekyb3d8bbwe/LocalState/games/com.mojang");
        let shared = if gdk.exists() { gdk.join("Shared/games/com.mojang") } else { uwp.clone() };
        let store = shared.join("launcher_instances");
        let marker = shared.join("launcher_active.txt");
        let active = fs::read_to_string(&marker).unwrap_or_default();
        let packs = if self.be_inst.is_empty() || self.be_inst == active { shared.clone() } else { store.join(&self.be_inst) };
        match sub {
            0 => self.items(ui, packs.join("behavior_packs")),
            1 => self.items(ui, packs.join("resource_packs")),
            2 => {
                if ui.button("ファイルをインポート(ゲームが起動します)").clicked() {
                    let files = rfd::FileDialog::new().add_filter("Bedrock", &["mcaddon", "mcpack", "mcworld", "mctemplate"]).pick_files();
                    for f in files.unwrap_or_default() {
                        if let Err(e) = open::that(&f) { self.log.push(e.to_string()); }
                    }
                }
                for (label, url) in [
                    ("マーケットプレイス", "https://www.minecraft.net/marketplace"),
                    ("MCPEDL", "https://mcpedl.com/"),
                    ("CurseForge (Bedrock)", "https://www.curseforge.com/minecraft-bedrock"),
                ] {
                    if ui.button(label).clicked() { self.browse(url); }
                }
            }
            _ => {
                ui.label(format!("Add-onインスタンス(適用中: {})", if active.is_empty() { "なし" } else { &active }));
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut self.be_inst, String::new(), "通常");
                    for n in names(&store) { ui.selectable_value(&mut self.be_inst, n.clone(), n); }
                });
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut self.name);
                    if ui.button("作成").clicked() && !self.name.is_empty() && self.name.chars().all(char::is_alphanumeric) {
                        for k in ["behavior_packs", "resource_packs"] { let _ = fs::create_dir_all(store.join(&self.name).join(k)); }
                    }
                    let apply = active.is_empty() && !self.be_inst.is_empty();
                    let restore = !active.is_empty();
                    let go = ui.add_enabled(apply, egui::Button::new("適用して起動")).clicked();
                    let back = ui.add_enabled(restore, egui::Button::new("元に戻す(ゲーム終了後)")).clicked();
                    if go || back {
                        let target = if go { self.be_inst.clone() } else { active.clone() };
                        let r: std::io::Result<()> = (|| {
                            if go { fs::write(&marker, &target)?; }
                            for k in ["behavior_packs", "resource_packs"] {
                                let (live, keep, inst) = (shared.join(k), shared.join(format!("{k}.original")), store.join(&target).join(k));
                                if go {
                                    fs::create_dir_all(&live)?;
                                    fs::rename(&live, &keep)?;
                                    fs::rename(&inst, &live)?;
                                } else if keep.exists() {
                                    if !inst.exists() { fs::rename(&live, &inst)?; }
                                    fs::rename(&keep, &live)?;
                                }
                            }
                            if back { fs::remove_file(&marker)?; }
                            Ok(())
                        })();
                        match r {
                            Ok(()) if go => { let _ = open::that("minecraft://"); }
                            Ok(()) => {}
                            Err(e) => self.log.push(format!("切替失敗: {e}({} を確認)", shared.display())),
                        }
                        self.cache.clear();
                    }
                });
                ui.label("ワールド一覧");
                if gdk.exists() {
                    for user in names(&gdk) { self.backup_list(ui, gdk.join(user).join("games/com.mojang/minecraftWorlds")); }
                } else {
                    self.backup_list(ui, uwp.join("minecraftWorlds"));
                }
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Log(s) => self.log.push(s),
                Msg::Versions(v) => { self.mc = v.first().cloned().unwrap_or_default(); self.versions = v; }
                Msg::Hits(h) => self.hits = h,
            }
        }
        let extra = self.log.len().saturating_sub(500);
        self.log.drain(..extra);
        egui::SidePanel::left("nav").exact_width(190.0).resizable(false).show(ctx, |ui| {
            ui.heading("MINECRAFT");
            for (p, t) in [(Page::Java, "Java"), (Page::Bedrock, "BE"), (Page::JServer, "Javaサーバー"), (Page::BServer, "BEサーバー")] {
                ui.add_space(8.0);
                if ui.add_sized([180.0, 48.0], egui::SelectableLabel::new(self.page == p, RichText::new(t).size(17.0))).clicked() { self.page = p; self.selected.clear(); self.marked.clear(); self.tab = if matches!(p, Page::Java | Page::JServer) { "Mods" } else { "Addons" }; }
            }
        });
        egui::TopBottomPanel::bottom("log").resizable(true).default_height(110.0).show(ctx, |ui| {
            egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink(false).show(ui, |ui| {
                for l in &self.log { ui.monospace(l); }
            });
        });
        egui::TopBottomPanel::top("tabs").show(ctx, |ui| ui.horizontal_wrapped(|ui| self.tabs(ui)));
        if matches!(self.page, Page::Java | Page::Bedrock) {
            egui::TopBottomPanel::bottom("play").show(ctx, |ui| ui.vertical_centered(|ui| {
                let java = self.page == Page::Java;
                if java {
                    let target = if self.instance.is_empty() { "未選択" } else { &self.instance };
                    ui.label(format!("{} / {target}", LAUNCHERS[self.launcher]));
                }
                let green = egui::Button::new(RichText::new("プレイ").size(24.0).color(Color32::WHITE))
                    .fill(Color32::from_rgb(56, 133, 39)).min_size(egui::vec2(240.0, 48.0));
                if ui.add(green).clicked() {
                    if java { self.open_launcher(); }
                    else if let Err(e) = open::that("minecraft://") { self.log.push(e.to_string()); }
                }
            }));
        }
        egui::CentralPanel::default().show(ctx, |ui| egui::ScrollArea::vertical().show(ui, |ui| self.body(ui)));
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        for c in self.running.values_mut() {
            if let Some(i) = c.stdin.as_mut() { let _ = writeln!(i, "stop"); }
            let _ = c.wait();
        }
    }
}

// WebView2の別ウィンドウ(自分自身を --web 付きで起動する)
fn web(url: &str) {
    use tao::{event::{Event, WindowEvent}, event_loop::{ControlFlow, EventLoop}, window::WindowBuilder};
    let events = EventLoop::new();
    let window = WindowBuilder::new().with_title("ブラウザ").build(&events).expect("window");
    let _view = wry::WebViewBuilder::new().with_url(url).build(&window).expect("WebView2");
    events.run(move |e, _, flow| {
        *flow = ControlFlow::Wait;
        if let Event::WindowEvent { event: WindowEvent::CloseRequested, .. } = e { *flow = ControlFlow::Exit; }
    });
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "--web" { web(&args[2]); return Ok(()); }
    eframe::run_native("MC Launcher", Default::default(), Box::new(|cc| {
        let mut fonts = egui::FontDefinitions::default();
        if let Ok(b) = fs::read("C:/Windows/Fonts/meiryo.ttc") {
            fonts.font_data.insert("jp".into(), egui::FontData::from_owned(b));
            for f in fonts.families.values_mut() { f.insert(0, "jp".into()); }
        }
        cc.egui_ctx.set_fonts(fonts);
        let mut v = egui::Visuals::dark();
        v.panel_fill = Color32::from_rgb(38, 36, 35);
        v.selection.bg_fill = Color32::from_rgb(0, 140, 70);
        cc.egui_ctx.set_visuals(v);
        let (tx, rx) = channel();
        let app = App {
            page: Page::Java, tx, rx, ctx: cc.egui_ctx.clone(), log: vec![], versions: vec![], hits: vec![],
            running: HashMap::new(), selected: String::new(), name: "myserver".into(), loader: "Paper",
            mc: String::new(), eula: false, cmd: String::new(), query: String::new(), instance: String::new(),
            new_instance: String::new(), java_loader: "fabric", launcher: 0, tab: "Mods", marked: Default::default(), kind: "mod", picked: PathBuf::new(), be_inst: String::new(), old_ver: String::new(), cache: HashMap::new(), dirs: HashMap::new(),
            exes: HashMap::from([(0, dirs::data_local_dir().unwrap_or_default().join("Programs/PrismLauncher/prismlauncher.exe"))]),
        };
        app.bg(|| Ok(Msg::Versions(versions()?)));
        Ok(Box::new(app))
    }))
}
