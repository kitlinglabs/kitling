//! GPUI actions shared by the desktop presentation layer.

#![allow(clippy::derive_partial_eq_without_eq)]

gpui::actions!(
    kitling,
    [
        ShowSkills,
        ShowAgents,
        ShowCommands,
        ShowInstructions,
        ShowPrompts,
        ShowContexts,
        ShowDiscover,
        RevealDiscover,
        ShowUsage,
        ShowEvals,
        RunEvals,
        ConfirmRunPopover,
        StopEvals,
        OpenTry,
        PreviousTry,
        NextTry,
        CloseTry,
        CloseDiscoverDetail,
        ShowSettings,
        ShowInterruptedChanges,
        StartNewLibrary,
        ShowSetup,
        SkipSetup,
        ContinueSetup,
        RetrySetup,
        ReturnToLibrary,
        RefreshStatus,
        NewResource,
        NewAgent,
        NewCommand,
        NewPrompt,
        NewContext,
        ImportResource,
        AddFromGit,
        CheckSourcesForUpdates,
        EditResource,
        DeleteResource,
        SaveResource,
        CancelEditor,
        ToggleSidebar,
        ToggleFps,
        FocusSearch,
        OpenGlobalSearch,
        ClearLibraryFilters,
        CloseResourceDetails,
        LeaveVersionHistory,
        NavigateBack,
        NavigateForward,
        SelectPreviousResource,
        SelectNextResource,
        SelectResourceLeft,
        SelectResourceRight,
        SelectFirstResource,
        SelectLastResource,
        OpenSelectedResource,
        ToggleResourceSelected,
        ExtendResourceSelectionUp,
        ExtendResourceSelectionDown,
        SelectAllResources,
        ShowAbout,
        CheckForUpdates,
        ShowWhatsNew,
        ShowGuide,
        ChooseHarnesses,
        ReportProblem,
        ChooseProjectFolder,
        ReviewProjectTrust,
        RemoveSelectedProject,
        OfferTeamPlugins,
        DismissTeamPlugins,
        ConfirmProjectTrust,
        ConfirmInstall,
        MinimizeWindow,
        ZoomWindow,
        CloseWindow,
        HideKitling,
        HideOtherApps,
        ShowAllApps,
        Quit
    ]
);

#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = kitling, no_json)]
pub(crate) struct ShowUpdatedSource(pub(crate) domain::identifiers::UpstreamSourceId);

#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = kitling, no_json)]
pub(crate) struct ShowResource(pub(crate) domain::identifiers::ResourceId);

#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = kitling, no_json)]
pub(crate) struct ShowVersionHistory(pub(crate) domain::identifiers::ResourceId);

/// Opens an approval link (`kitling://approval/<id>`) the app was asked to open: shows where its
/// decision is made, or says nothing waits. It never decides anything itself.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = kitling, no_json)]
pub(crate) struct OpenApprovalLink(pub(crate) domain::approval_link::ApprovalLink);

/// Opens a Discover link (`kitling://discover/<owner>/<repository>[/<skill>]`) the app was asked
/// to open: shows that directory entry's page in Discover. It never installs anything itself.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = kitling, no_json)]
pub(crate) struct OpenDiscoverLink(pub(crate) domain::discover_link::DiscoverLink);

/// Opens a shared skill (`.zip`) the app was asked to open (Open With in Finder, or a zip
/// dropped on the Dock icon): shows the Install sheet for it. It never installs anything itself.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = kitling, no_json)]
pub(crate) struct OpenSharedSkill(pub(crate) std::path::PathBuf);
