#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContextKind {
    Acquisition,
    DetachedAcquisition,
    Analysis,
    Diagnostic,
}

#[derive(Clone, Copy)]
pub(super) enum Command {
    PreviousZoom,
    AutoRange,
    AutoScale,
    Separator,
    DataTip,
    AcquisitionCursor,
    AnalysisCursor,
    ClearTips,
    Rename,
    LegendSize,
    Delete,
    Manage,
    Copy,
}

impl Command {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::PreviousZoom => "返回上一缩放",
            Self::AutoRange => "自动范围",
            Self::AutoScale => "自动缩放",
            Self::Separator => "",
            Self::DataTip => "数据标注",
            Self::AcquisitionCursor => "游标读数",
            Self::AnalysisCursor => "读数游标",
            Self::ClearTips => "清除数据标注",
            Self::Rename => "重命名图例",
            Self::LegendSize => "图例大小…",
            Self::Delete => "删除当前曲线",
            Self::Manage => "管理当前图窗曲线",
            Self::Copy => "复制图像",
        }
    }
}

pub(super) fn commands(kind: ContextKind) -> &'static [Command] {
    use Command::*;
    match kind {
        ContextKind::Acquisition => &[PreviousZoom, AutoRange, Separator, AcquisitionCursor],
        ContextKind::DetachedAcquisition => &[AutoRange, DataTip, ClearTips],
        ContextKind::Analysis => &[
            PreviousZoom, AutoScale, Separator, DataTip, AnalysisCursor, ClearTips, Separator,
            Rename, LegendSize, Delete, Manage, Separator, Copy,
        ],
        ContextKind::Diagnostic => &[
            PreviousZoom, AutoScale, Separator, DataTip, AnalysisCursor, ClearTips, Separator,
            Rename, LegendSize, Separator, Copy,
        ],
    }
}
