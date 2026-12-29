//! Lucide icons (assets/icons, ISC licence), drawn in the colour of their element.
use super::theme;
use rune::El;

macro_rules! icons {
    ($($name:ident = $file:literal,)*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Icon { $($name,)* }

        impl Icon {
            fn svg(self) -> &'static rune::Icon {
                match self {
                    $(Icon::$name => {
                        static SVG: rune::Icon = rune::Icon::svg(
                            $file,
                            include_str!(concat!("../../assets/icons/", $file, ".svg")),
                        );
                        &SVG
                    })*
                }
            }
        }
    };
}

icons! {
    LoaderCircle = "loader-circle",
    ChevronDown = "chevron-down",
    MessageCircleMore = "message-circle-more",
    CircleDashed = "circle-dashed",
    Phone = "phone",
    PhoneOff = "phone-off",
    PhoneMissed = "phone-missed",
    PhoneOutgoing = "phone-outgoing",
    PhoneIncoming = "phone-incoming",
    MicOff = "mic-off",
    Users = "users",
    UserPlus = "user-plus",
    AppWindow = "app-window",
    Maximize2 = "maximize-2",
    Hand = "hand",
    MonitorUp = "monitor-up",
    Star = "star",
    ZoomIn = "zoom-in",
    ZoomOut = "zoom-out",
    MessageSquareText = "message-square-text",
    Archive = "archive",
    Puzzle = "puzzle",
    Settings = "settings",
    CircleUserRound = "circle-user-round",
    Search = "search",
    Video = "video",
    VideoOff = "video-off",
    EllipsisVertical = "ellipsis-vertical",
    FaceSlightlySmiling = "face-slightly-smiling",
    Mic = "mic",
    SendHorizontal = "send-horizontal",
    X = "x",
    Minus = "minus",
    Square = "square",
    Copy = "copy",
    ChevronRight = "chevron-right",
    ArrowLeft = "arrow-left",
    Bell = "bell",
    Pencil = "pencil",
    Pin = "pin",
    Check = "check",
    CheckCheck = "check-check",
    Image = "image",
    FileText = "file-text",
    Sticker = "sticker",
    ChartColumn = "chart-column",
    BellOff = "bell-off",
    Reply = "reply",
    Download = "download",
    Play = "play",
    Pause = "pause",
    Volume2 = "volume-2",
    VolumeX = "volume-x",
    LogOut = "log-out",
    Clock = "clock",
    Link = "link",
    Heart = "heart",
    Trash = "trash",
    Forward = "forward",
    Plus = "plus",
    Info = "info",
    MessageSquare = "message-square",
    CircleMinus = "circle-minus",
    Ban = "ban",
    TailIn = "tail-in",
    TailOut = "tail-out",
    List = "list",
    LayoutTemplate = "layout-template",
    RectangleEllipsis = "rectangle-ellipsis",
    Lock = "lock",
    Key = "key",
    Database = "database",
    Keyboard = "keyboard",
}

/// An icon in the muted colour; `.color(..)` changes it.
pub(crate) fn icon(name: Icon, size: f32) -> El {
    rune::icon(name.svg(), size).color(rune::Color::srgb(theme::muted()))
}
