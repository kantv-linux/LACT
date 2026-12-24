mod about_dialog;
pub(crate) mod components;
mod detachable_page;
mod gpu_selector;
mod info_dialog;
pub(crate) mod msg;
mod page_navigation;
pub(crate) mod pages;
mod preferences_dialog;
pub(crate) mod utils;

use crate::{
    APP_ID, CONFIG, I18N,
    app::{
        about_dialog::{AboutDialog, AboutDialogMsg},
        components::loader,
        gpu_selector::GpuSelector,
        info_dialog::{InfoDialog, InfoDialogData, InfoDialogId, InfoDialogMsg},
        pages::{
            displays_page::DisplaysPage,
            graphs_page::{GraphsPage, GraphsPageMsg},
            process_monitor_page::{ProcessMonitorPage, ProcessMonitorPageMsg},
        },
        preferences_dialog::{PreferencesDialog, PreferencesDialogMsg},
        utils::ext::RelmLaunchable as _,
    },
    config::WindowSize,
};
use adw::prelude::*;
use anyhow::{Context, anyhow};
use gtk::{
    gio,
    glib::{self, clone},
};
use i18n_embed_fl::fl;
use lact_client::DaemonClient;
use lact_schema::{
    DeviceApiInfo, DeviceListEntry, DeviceStats, DeviceType,
    args::GuiArgs,
};
use msg::AppMsg;
use page_navigation::{PageEntry, PageNavigation, PageNavigationInit, PageNavigationMsg};
use pages::{
    PageId, PageUpdate,
    crash_page::CrashPage,
    info_page::InformationPage,
    software_page::{SoftwarePage, SoftwarePageMsg},
};
use relm4::{
    AsyncComponentSender, Component, ComponentController, MessageBroker, RelmObjectExt, RelmWidgetExt,
    actions::{AccelsPlus, ActionGroupName, ActionName as _, RelmAction, RelmActionGroup},
    binding::BoolBinding,
    loading_widgets::LoadingWidgets,
    new_action_group, new_stateful_action, new_stateless_action,
    prelude::{AsyncComponent, AsyncComponentParts},
    tokio::{self, time::sleep},
    view,
};
use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};
use tracing::{debug, error, trace, warn};
use utils::ext::RelmDefaultLauchable;
use utils::styles;

pub(crate) static APP_BROKER: MessageBroker<AppMsg> = MessageBroker::new();

const PROCESS_POLL_INTERVAL_MS: u64 = 1500;
const NVIDIA_RECOMMENDED_MIN_VERSION: u32 = 560;
const DEFAULT_WINDOW_WIDTH: i32 = 1100;
const DEFAULT_WINDOW_HEIGHT: i32 = 750;

macro_rules! setup_actions {
    ($(($grp:ident, $action:ty, $callback:expr),)*) => {
        $(
            $grp.add_action(RelmAction::<$action>::new_stateless(move |_| $callback));
        )*
    };
}

pub struct AppModel {
    daemon_client: DaemonClient,
    preferences_dialog: relm4::Controller<PreferencesDialog>,
    about_dialog: relm4::Controller<AboutDialog>,
    info_dialog: relm4::Controller<InfoDialog>,

    ui_sensitive: BoolBinding,

    info_page: relm4::Controller<InformationPage>,
    software_page: relm4::Controller<SoftwarePage>,
    displays_page: relm4::Controller<DisplaysPage>,
    process_monitor_page: relm4::Controller<ProcessMonitorPage>,
    graphs_page: relm4::Controller<GraphsPage>,
    crash_page: relm4::Controller<CrashPage>,
    page_navigation: relm4::Controller<PageNavigation>,

    gpu_selector: relm4::Controller<GpuSelector>,
    stats_task_handle: Option<glib::JoinHandle<()>>,

    application: gtk::Application,
}

#[relm4::component(pub, async)]
impl AsyncComponent for AppModel {
    type Init = GuiArgs;

    type Input = AppMsg;
    type Output = ();
    type CommandOutput = ();

    menu! {
        app_menu: {
            section! {
                &fl!(I18N, "generate-debug-snapshot") => GenerateDebugSnapshotAction,
            },
            section! {
                &fl!(I18N, "preferences") => PreferencesAction,
                &fl!(I18N, "about") => AboutAction,
            },
        }
    }

    view! {
        #[root]
        adw::ApplicationWindow::builder()
            .default_height(CONFIG.read().window_size.map_or(DEFAULT_WINDOW_HEIGHT, |size| size.height))
            .default_width(CONFIG.read().window_size.map_or(DEFAULT_WINDOW_WIDTH, |size| size.width))
            .icon_name(APP_ID)
            .title("LACT")
            .build() {
                #[name = "toast_overlay"]
                adw::ToastOverlay {
                    #[wrap(Some)]
                    #[name = "root_box"]
                    set_child = &gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,

                    #[name = "navbar"]
                    adw::NavigationSplitView {
                        set_expand: true,
                        set_min_sidebar_width: 230.0,
                        set_max_sidebar_width: 230.0,

                        #[wrap(Some)]
                        set_sidebar = &adw::NavigationPage {
                            set_title: "LACT",

                            #[wrap(Some)]
                            #[name = "sidebar_view"]
                            set_child = &adw::ToolbarView {
                                add_top_bar = &adw::HeaderBar {
                                    set_show_end_title_buttons: false,
                                },

                                #[wrap(Some)]
                                set_content = &gtk::Box {
                                    set_orientation: gtk::Orientation::Vertical,
                                    set_vexpand: true,
                                    add_css_class: "main-sidebar-container",
                                    add_binding: (&model.ui_sensitive, "sensitive"),

                                    model.gpu_selector.widget().clone() {},

                                    model.page_navigation.widget(),
                                },
                            },
                        },

                        #[wrap(Some)]
                        #[name = "content_page"]
                        set_content = &adw::NavigationPage {

                            #[wrap(Some)]
                            set_child = &adw::ToolbarView {
                                #[name = "content_header"]
                                add_top_bar = &adw::HeaderBar {
                                    pack_end = &gtk::MenuButton {
                                        set_icon_name: "open-menu-symbolic",
                                        set_tooltip_text: Some(&fl!(I18N, "menu")),
                                        set_menu_model: Some(&app_menu),
                                        add_binding: (&model.ui_sensitive, "sensitive"),
                                    },

                                    pack_end = &model.page_navigation.widgets().header_stack.clone(),
                                },

                                #[wrap(Some)]
                                #[name = "root_stack"]
                                set_content = &model.page_navigation.widgets().stack.clone() -> gtk::Stack {
                                    add_binding: (&model.ui_sensitive, "sensitive"),

                                    add_named[Some(PageId::Crash.as_str())] = model.crash_page.widget(),

                                    set_visible_child_name: &CONFIG.read().selected_tab,
                                    connect_visible_child_name_notify[content_page] => move |stack| {
                                        if let Some(child) = stack.visible_child() {
                                            let page = stack.page(&child);
                                            content_page.set_title(&page.title().unwrap_or_default());

                                            let name = stack.visible_child_name().unwrap().to_string();
                                            if name != PageId::Crash.as_str() {
                                                CONFIG.write().edit(|config| {
                                                    config.selected_tab = name;
                                                });
                                            }
                                        }
                                    },
                                },
                            }
                        }
                    },
                }
                }
            },
    }

    fn init_loading_widgets(root: Self::Root) -> Option<LoadingWidgets> {
        let loader_picture = loader::new();

        view! {
            #[local]
            root {
                #[name = "loading_box"]
                gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,
                    set_valign: gtk::Align::Center,
                    set_halign: gtk::Align::Center,

                    #[local_ref]
                    loader_picture -> gtk::Picture {
                    }
                }
            }
        }

        Some(LoadingWidgets::new(root, loading_box))
    }

    async fn init(
        _args: Self::Init,
        root: Self::Root,
        sender: AsyncComponentSender<Self>,
    ) -> AsyncComponentParts<Self> {
        // 1. apply UI styles,
        // 2. spawn the embedded read-only backend,
        // 3. fetch system/device info,
        // 4. resolve selected GPU,
        // 5. build child components,
        // 6. load initial GPU data.

        let application = root
            .application()
            .expect("Failed to get application from root window");

        relm4::set_global_css_with_priority(styles::COMBINED_CSS, styles::APPLICATION_CSS_PRIORITY);
        root.settings().set_gtk_icon_theme_name(Some("Adwaita"));

        if let Err(err) = styles::apply_theme(CONFIG.read().theme) {
            error!("could not apply theme: {err:#}");
        }
        CONFIG.read().color_scheme.apply();

        let daemon_client = create_embedded_connection()
            .await
            .expect("Could not spawn embedded daemon");

        let system_info = daemon_client
            .get_system_info()
            .await
            .expect("Could not fetch system info");

        let devices = daemon_client
            .list_devices()
            .await
            .expect("Could not list devices");
        let initial_gpu_id = AppModel::init_gpu_selection(&devices);

        let info_page = InformationPage::detach_default();
        let displays_page = DisplaysPage::detach_default();
        let process_monitor_page = ProcessMonitorPage::detach_default();
        let graphs_page = GraphsPage::detach_default();

        let software_page = SoftwarePage::detach((system_info, daemon_client.embedded));

        let ui_sensitive = BoolBinding::new(false);
        let page_navigation = PageNavigation::detach(PageNavigationInit {
            pages: vec![
                PageEntry::new(
                    PageId::Info,
                    fl!(I18N, "info-page"),
                    info_page.widget().clone().upcast(),
                ),
                PageEntry::new(
                    PageId::Software,
                    fl!(I18N, "software-page"),
                    software_page.widget().clone().upcast(),
                ),
                PageEntry::new(
                    PageId::Displays,
                    fl!(I18N, "displays-page"),
                    displays_page.widget().clone().upcast(),
                ),
                PageEntry::new(
                    PageId::ProcessMonitor,
                    fl!(I18N, "process-monitor-page"),
                    process_monitor_page.widget().clone().upcast(),
                ),
                PageEntry {
                    id: PageId::Graphs,
                    title: fl!(I18N, "historical-data-title"),
                    content: graphs_page.widget().clone().upcast(),
                    header_end: Some(graphs_page.widgets().header_actions.clone().upcast()),
                    clamped: false,
                },
            ],
            parent: root.clone(),
            sensitive: ui_sensitive.clone(),
        });

        let crash_page = CrashPage::launch_default().forward(sender.input_sender(), |msg| msg);

        let preferences_dialog = PreferencesDialog::detach(root.clone());

        let about_dialog = AboutDialog::detach(root.clone());

        let info_dialog =
            InfoDialog::launch(root.clone()).forward(sender.input_sender(), |msg| msg);

        let gpu_selector = GpuSelector::builder()
            .launch((devices, initial_gpu_id.clone()))
            .forward(sender.input_sender(), AppMsg::SelectGpu);

        // create action group and actions for app menu
        // action group and actions are declared at the bottom of the file
        let mut actions = RelmActionGroup::<AppActionGroup>::new();
        setup_actions! {
            (actions, GenerateDebugSnapshotAction, APP_BROKER.send(AppMsg::DebugSnapshot)),
            (actions, PreferencesAction, APP_BROKER.send(AppMsg::ShowPreferencesDialog)),
            (actions, AboutAction, APP_BROKER.send(AppMsg::ShowAboutDialog)),
            (actions, QuitAction, APP_BROKER.send(AppMsg::Quit)),
        }

        let select_page_action =
            RelmAction::<SelectPageAction>::new_with_target_value(|_, page_id| {
                APP_BROKER.send(AppMsg::SelectPage(page_id))
            });
        actions.add_action(select_page_action);

        application.set_accelerators_for_action::<PreferencesAction>(&["<Control>comma"]);
        application.set_accelerators_for_action::<QuitAction>(&["<Control>q"]);

        for (i, page_id) in (PageId::NAVIGATABLE).iter().enumerate() {
            let name = gio::Action::print_detailed_name(
                &SelectPageAction::action_name(),
                Some(&page_id.to_variant()),
            );
            application.set_accels_for_action(&name, &[&format!("<Control>{}", i + 1)]);
        }

        root.insert_action_group(AppActionGroup::NAME, Some(&actions.into_action_group()));

        let mut model = AppModel {
            daemon_client,
            preferences_dialog,
            about_dialog,
            info_dialog,
            info_page,
            software_page,
            crash_page,
            displays_page,
            process_monitor_page,
            graphs_page,
            page_navigation,
            gpu_selector,
            ui_sensitive,
            stats_task_handle: None,
            application,
        };

        if let Some(gpu_id) = initial_gpu_id
            && let Err(err) = model.update_gpu_data_full(gpu_id, sender.clone()).await
        {
            sender.input(AppMsg::Error(Arc::new(err)));
        }

        let widgets = view_output!();

        root.connect_close_request(|root| {
            let width = root.width();
            let height = root.height();

            if width > 0 && height > 0 {
                CONFIG.write().edit(|config| {
                    config.window_size = Some(WindowSize { width, height });
                });
            }

            root.application().unwrap().quit();

            glib::Propagation::Proceed
        });

        if let Some(child) = widgets.root_stack.visible_child() {
            let page = widgets.root_stack.page(&child);
            widgets
                .content_page
                .set_title(&page.title().unwrap_or_default());
        }

        let task_sender = sender.clone();
        sender.command(move |_, shutdown| {
            shutdown
                .register(async move {
                    loop {
                        task_sender.input(AppMsg::FetchProcessList);
                        sleep(Duration::from_millis(PROCESS_POLL_INTERVAL_MS)).await;
                    }
                })
                .drop_on_shutdown()
        });

        AsyncComponentParts { model, widgets }
    }

    async fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        msg: Self::Input,
        sender: AsyncComponentSender<Self>,
        root: &Self::Root,
    ) {
        trace!("processing state update");
        if let Err(err) = self.handle_msg(msg, sender.clone(), root, widgets).await {
            self.info_dialog
                .emit(InfoDialogMsg::Show(Box::new(InfoDialogData {
                    id: InfoDialogId::Error,
                    heading: fl!(I18N, "error-heading"),
                    stacktrace: Some(format!("{err:?}")),
                    body: format!("{err:#}"),
                    ..Default::default()
                })));

            root.present();
        }
        self.update_view(widgets, sender);
    }

    async fn update_cmd(
        &mut self,
        _msg: Self::CommandOutput,
        _sender: AsyncComponentSender<Self>,
        _root: &Self::Root,
    ) {
    }
}

impl AppModel {
    async fn handle_msg(
        &mut self,
        msg: AppMsg,
        sender: AsyncComponentSender<Self>,
        root: &adw::ApplicationWindow,
        widgets: &AppModelWidgets,
    ) -> Result<(), Arc<anyhow::Error>> {
        match msg {
            AppMsg::Error(err) => return Err(err),

            AppMsg::ReloadData { full } => {
                let gpu_id = Self::get_selected_gpu_id()?;
                if full {
                    self.update_gpu_data_full(gpu_id, sender).await?;
                } else {
                    self.update_gpu_data(gpu_id, sender).await?;
                }
            }
            AppMsg::ReloadApiInfo => {
                let gpu_id = Self::get_selected_gpu_id()?;
                match self.daemon_client.get_device_api_info(&gpu_id).await {
                    Ok(api_info) => {
                        self.software_page
                            .emit(SoftwarePageMsg::DeviceApiInfo(Some(api_info)));
                    }
                    Err(err) => {
                        error!("could not fetch API info: {err:#}");
                        self.software_page.emit(SoftwarePageMsg::DeviceApiInfo(Some(
                            DeviceApiInfo::default(),
                        )));
                    }
                }
            }
            AppMsg::ShowPreferencesDialog => {
                self.preferences_dialog.emit(PreferencesDialogMsg::Show);
            }
            AppMsg::ExperimentalFeaturesChanged => {
                sender.input(AppMsg::ReloadData { full: false });
            }
            AppMsg::ShowAboutDialog => {
                self.about_dialog.emit(AboutDialogMsg::Show);
            }
            AppMsg::SelectGpu(gpu_id) => {
                Self::set_selected_gpu_id(gpu_id);
                sender.input(AppMsg::ReloadData { full: true });
            }
            AppMsg::Stats(stats) => {
                let update = PageUpdate::Stats(stats.clone());

                self.info_page.emit(update.clone());
                self.graphs_page.emit(GraphsPageMsg::Stats {
                    stats,
                    selected_gpu_id: None,
                });
            }
            AppMsg::SelectPage(page_id) => {
                if widgets.sidebar_view.is_sensitive() && self.ui_sensitive.value() {
                    self.page_navigation.emit(PageNavigationMsg::Show(page_id));
                }
            }
            AppMsg::DebugSnapshot => {
                self.generate_debug_snapshot(root, widgets)
                    .await
                    .context("Could not generate snapshot")?;
            }
            AppMsg::FetchProcessList => {
                if widgets.root_stack.visible_child_name().as_deref()
                    == Some(PageId::ProcessMonitor.as_str())
                    && let Ok(gpu_id) = Self::get_selected_gpu_id()
                {
                    match self.daemon_client.get_process_list(&gpu_id).await {
                        Ok(process_list) => {
                            self.process_monitor_page
                                .emit(ProcessMonitorPageMsg::Data(process_list));
                        }
                        Err(err) => {
                            warn!("could not fetch process list: {err:#}");
                        }
                    }
                }
            }
            AppMsg::Crash(message) => {
                self.page_navigation.emit(PageNavigationMsg::CloseWindows);
                // we cannot be sure that the application is fully functional after a crash
                // even though the main loop is restored via crash handler, we want user to restart
                // this is why navigation controls are disabled
                widgets.sidebar_view.set_sensitive(false);
                widgets.content_header.set_sensitive(false);

                self.ui_sensitive.set_value(true);
                widgets
                    .root_stack
                    .set_visible_child_name(PageId::Crash.as_str());
                self.crash_page.emit(message);

                if let Some(handle) = self.stats_task_handle.take() {
                    handle.abort();
                }
            }
            AppMsg::Quit => {
                self.application.quit();
            }
        }
        Ok(())
    }

    fn init_gpu_selection(devices: &[DeviceListEntry]) -> Option<String> {
        let configured_gpu_id = CONFIG.read().selected_gpu.clone();

        let selected_gpu_id = configured_gpu_id
            .filter(|gpu_id| devices.iter().any(|device| device.id == *gpu_id))
            .or_else(|| {
                devices
                    .iter()
                    .find(|device| device.device_type == DeviceType::Dedicated)
                    .map(|device| device.id.clone())
            })
            .or_else(|| devices.first().map(|device| device.id.clone()))?;

        debug!("selecting gpu id {selected_gpu_id}");
        Self::set_selected_gpu_id(selected_gpu_id.clone());
        Some(selected_gpu_id)
    }

    fn set_selected_gpu_id(gpu_id: String) {
        if !Self::get_selected_gpu_id().is_ok_and(|current_id| current_id == gpu_id) {
            CONFIG.write().edit(|config| {
                config.selected_gpu = Some(gpu_id);
            });
        }
    }

    fn get_selected_gpu_id() -> anyhow::Result<String> {
        CONFIG
            .read()
            .selected_gpu
            .clone()
            .context("No GPU selected")
    }

    async fn update_gpu_data_full(
        &mut self,
        gpu_id: String,
        sender: AsyncComponentSender<AppModel>,
    ) -> anyhow::Result<()> {
        self.ui_sensitive.set_value(false);
        self.software_page
            .emit(SoftwarePageMsg::DeviceApiInfo(None));

        let daemon_client = self.daemon_client.clone();
        let info_buf = daemon_client
            .get_device_info(&gpu_id, Some(false))
            .await
            .context("Could not fetch info")?;
        let info = Arc::new(info_buf);

        // Plain `nvidia` means that the nvidia driver is loaded, but it does not contain a version fetched from NVML
        if info.driver == "nvidia" {
            sender.input(AppMsg::Error(Arc::new(anyhow!("Nvidia driver detected, but the management library (libnvidia-ml) could not be loaded. Install the Nvidia driver with CUDA/NVML support to see GPU stats."))));
        } else if let Some(nvidia_version) = info.driver.strip_prefix("nvidia ")
            && let Some(major_version) = nvidia_version
                .split('.')
                .next()
                .and_then(|version| version.parse::<u32>().ok())
            && major_version < NVIDIA_RECOMMENDED_MIN_VERSION
        {
            sender.input(AppMsg::Error(Arc::new(anyhow!("Old Nvidia driver version detected ({major_version}), some features might be missing. Driver version {NVIDIA_RECOMMENDED_MIN_VERSION} or newer is recommended."))));
        }

        let update = PageUpdate::Info(info.clone());
        self.info_page.emit(update);

        sender.input(AppMsg::ReloadApiInfo);

        let vram_clock_ratio = info
            .drm_info
            .as_ref()
            .map(|info| info.vram_clock_ratio)
            .unwrap_or(1.0);
        self.graphs_page
            .emit(GraphsPageMsg::VramClockRatio(vram_clock_ratio));

        let displays_info = self
            .daemon_client
            .get_displays_info(&gpu_id)
            .await
            .inspect_err(|err| {
                warn!("could not fetch displays info: {err:#}");
            })
            .unwrap_or_default();
        self.displays_page.emit(displays_info);

        let stats = self.update_gpu_data(gpu_id.clone(), sender).await?;

        self.graphs_page.emit(GraphsPageMsg::Stats {
            stats,
            selected_gpu_id: Some(gpu_id),
        });

        self.ui_sensitive.set_value(true);

        Ok(())
    }

    async fn update_gpu_data(
        &mut self,
        gpu_id: String,
        sender: AsyncComponentSender<AppModel>,
    ) -> anyhow::Result<Arc<DeviceStats>> {
        if let Some(stats_task) = self.stats_task_handle.take() {
            stats_task.abort();
        }

        debug!("updating info for gpu {gpu_id}");

        let info = self
            .daemon_client
            .get_device_info(&gpu_id, Some(false))
            .await
            .context("Could not fetch info")?;
        let info = Arc::new(info);

        self.info_page.emit(PageUpdate::Info(info));

        let stats = self
            .daemon_client
            .get_device_stats(&gpu_id)
            .await
            .context("Could not fetch stats")?;
        let stats = Arc::new(stats);

        let update = PageUpdate::Stats(stats.clone());
        self.info_page.emit(update);

        self.stats_task_handle = Some(start_stats_update_loop(
            gpu_id.to_owned(),
            self.daemon_client.clone(),
            sender,
        ));

        Ok(stats)
    }

    async fn generate_debug_snapshot(
        &self,
        root: &adw::ApplicationWindow,
        widgets: &AppModelWidgets,
    ) -> anyhow::Result<()> {
        let path = self.daemon_client.generate_debug_snapshot().await?;

        let toast = adw::Toast::builder()
            .title(format!("Debug snapshot saved at {path}"))
            .button_label("Copy path")
            .use_markup(false)
            .build();
        toast.connect_button_clicked(clone!(
            #[strong]
            root,
            #[strong]
            path,
            move |_| {
                root.clipboard().set_text(&path);
            }
        ));
        widgets.toast_overlay.add_toast(toast);

        Ok(())
    }
}

fn start_stats_update_loop(
    gpu_id: String,
    daemon_client: DaemonClient,
    sender: AsyncComponentSender<AppModel>,
) -> glib::JoinHandle<()> {
    debug!("spawning new stats update task");
    relm4::spawn_local(async move {
        loop {
            let duration = Duration::from_millis(CONFIG.read().stats_poll_interval_ms as u64);
            tokio::time::sleep(duration).await;

            match daemon_client.get_device_stats(&gpu_id).await {
                Ok(stats) => {
                    sender.input(AppMsg::Stats(Arc::new(stats)));
                }
                Err(err) => {
                    error!("could not fetch stats: {err:#}");
                }
            }
        }
    })
}

async fn create_embedded_connection() -> anyhow::Result<DaemonClient> {
    let (server_stream, client_stream) = UnixStream::pair()?;
    client_stream.set_nonblocking(true)?;
    server_stream.set_nonblocking(true)?;

    std::thread::spawn(move || {
        if let Err(err) = lact_daemon::run_embedded(server_stream) {
            error!("Builtin daemon error: {err}");
        }
    });

    DaemonClient::from_stream(client_stream, true)
}

new_action_group!(pub AppActionGroup, "app");
new_stateless_action!(pub GenerateDebugSnapshotAction, AppActionGroup, "generate-debug-snapshot");
new_stateless_action!(pub PreferencesAction, AppActionGroup, "preferences");
new_stateless_action!(pub AboutAction, AppActionGroup, "about");
new_stateful_action!(pub SelectPageAction, AppActionGroup, "select-page", PageId, ());
new_stateless_action!(pub QuitAction, AppActionGroup, "quit");
