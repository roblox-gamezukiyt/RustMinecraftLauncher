use super::*;

impl App {
    pub fn server_dir(&self) -> PathBuf {
        Path::new("servers").join(if self.selected.is_empty() { "_none" } else { &self.selected })
    }

    fn external(&mut self, key: usize, title: &str) {
        if !self.exes.get(&key).is_some_and(|p| p.exists()) {
            match rfd::FileDialog::new().set_title(format!("{title} の実行ファイルを選択")).pick_file() {
                Some(f) => { self.exes.insert(key, f); }
                None => return,
            }
        }
        if let Err(e) = Command::new(&self.exes[&key]).spawn() { self.log.push(e.to_string()); }
    }

    pub fn tabs(&mut self, ui: &mut egui::Ui) {
        let bedrock = matches!(self.page, Page::Bedrock | Page::BServer);
        let mut tabs = if bedrock { vec!["Addons", "ResourcePacks", "World", "Server", "Instance", "Discovery"] }
            else { vec!["Mods", "ResourcePacks", "Shader", "World", "Server", "Instance", "Discovery"] };
        if self.page == Page::JServer { tabs.push("Plugins"); }
        let kind = fs::read_to_string(self.server_dir().join("loader.txt")).unwrap_or_default();
        for t in tabs {
            let ok = match (self.page, t) {
                (Page::JServer, "Shader") => false,
                (Page::JServer, "Plugins") => !["Forge", "NeoForge", "Fabric", "Vanilla"].contains(&kind.as_str()),
                _ => true,
            };
            if ui.add_enabled(ok, egui::SelectableLabel::new(self.tab == t, RichText::new(t).size(16.0))).clicked() { self.tab = t; }
        }
    }

    pub fn body(&mut self, ui: &mut egui::Ui) {
        let server = self.server_dir();
        let has = !self.selected.is_empty();
        match (self.page, self.tab) {
            (Page::JServer | Page::BServer, "Server") => self.server_page(ui),
            (Page::JServer | Page::BServer, "Instance") => {
                let bedrock = self.page == Page::BServer;
                for s in names(Path::new("servers")) {
                    if Path::new("servers").join(&s).join("bedrock_server.exe").exists() == bedrock {
                        ui.selectable_value(&mut self.selected, s.clone(), s);
                    }
                }
            }
            (Page::JServer | Page::BServer, t) if t != "Discovery" && !has => { ui.label("Instanceタブでサーバーを選んでください"); }
            (Page::JServer, "Plugins") => self.items(ui, server.join("plugins")),
            (Page::JServer, "World") => self.backup_list_one(ui, server.join("world")),
            (Page::JServer, "ResourcePacks") => {
                ui.label("配布用リソースパックの直リンクURL(再起動で反映)");
                ui.text_edit_singleline(&mut self.query);
                if ui.button("server.propertiesに設定").clicked() {
                    let f = server.join("server.properties");
                    let old = fs::read_to_string(&f).unwrap_or_default();
                    let mut l: Vec<String> = old.lines().filter(|l| !l.starts_with("resource-pack=")).map(Into::into).collect();
                    l.push(format!("resource-pack={}", self.query.trim()));
                    if let Err(e) = fs::write(f, l.join("\n") + "\n") { self.log.push(e.to_string()); }
                }
            }
            (Page::BServer, "Addons") => self.items(ui, server.join("behavior_packs")),
            (Page::BServer, "ResourcePacks") => self.items(ui, server.join("resource_packs")),
            (Page::BServer, "World") => self.items(ui, server.join("worlds")),
            (Page::Java, "World") => { let d = self.game_dir().join("saves"); self.backup_list(ui, d) }
            (Page::Bedrock, "World") => {
                let base = dirs::config_dir().unwrap_or_default().join("Minecraft Bedrock/Users");
                if base.exists() {
                    for u in names(&base) { self.backup_list(ui, base.join(u).join("games/com.mojang/minecraftWorlds")); }
                } else {
                    let d = dirs::data_local_dir().unwrap_or_default().join("Packages/Microsoft.MinecraftUWP_8wekyb3d8bbwe/LocalState/games/com.mojang/minecraftWorlds");
                    self.backup_list(ui, d);
                }
            }
            (_, "Server") => { ui.label("マルチプレイのサーバー一覧への追加は、まだ未対応です"); }
            (Page::Bedrock | Page::BServer, t) => {
                if t == "Instance" {
                    ui.horizontal(|ui| {
                        if ui.button("BedrockLauncherを開く(旧版)").clicked() { self.external(10, "BedrockLauncher"); }
                        if ui.button("LeviLauncherを開く(旧版)").clicked() { self.external(11, "LeviLauncher"); }
                    });
                }
                self.bedrock_page(ui, match t { "Addons" => 0, "ResourcePacks" => 1, "Discovery" => 2, _ => 3 });
            }
            (_, t) => {
                if t == "Instance" && ui.button("Horizon Launcherを開く(Rust版Java)").clicked() { self.external(12, "Horizon Launcher"); }
                if t == "Shader" { ui.label("シェーダーのzipには通常アイコンが入っていません"); }
                self.java_page(ui, match t { "Mods" => 0, "ResourcePacks" => 1, "Shader" => 2, "Discovery" => 3, _ => 4 });
            }
        }
    }

    fn backup_list_one(&mut self, ui: &mut egui::Ui, world: PathBuf) {
        if ui.button("ワールドをバックアップ(サーバー停止中に)").clicked() {
            let t = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
            let dest = Path::new("backups").join(format!("{}_{t}.zip", self.selected));
            self.bg(move || { zip_dir(&world, &dest)?; Ok(Msg::Log(format!("保存: {}", dest.display()))) });
        }
    }
}
