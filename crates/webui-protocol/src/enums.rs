// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

//! Protocol enum types shared by build-time IR and the compact `WUP2` runtime.

/// Per-component client work scheduling policy.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum ComponentWorkPolicy {
    #[default]
    Eager = 0,
    LazyHydration = 1,
    LazyRender = 2,
    Interaction = 3,
    LazyRenderInteraction = 4,
}

impl ComponentWorkPolicy {
    /// Canonical uppercase identifier name.
    #[must_use]
    pub const fn as_str_name(&self) -> &'static str {
        match self {
            Self::Eager => "COMPONENT_WORK_POLICY_EAGER",
            Self::LazyHydration => "COMPONENT_WORK_POLICY_LAZY_HYDRATION",
            Self::LazyRender => "COMPONENT_WORK_POLICY_LAZY_RENDER",
            Self::Interaction => "COMPONENT_WORK_POLICY_INTERACTION",
            Self::LazyRenderInteraction => "COMPONENT_WORK_POLICY_LAZY_RENDER_INTERACTION",
        }
    }

    /// Parse from canonical uppercase identifier name.
    #[must_use]
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "COMPONENT_WORK_POLICY_EAGER" => Some(Self::Eager),
            "COMPONENT_WORK_POLICY_LAZY_HYDRATION" => Some(Self::LazyHydration),
            "COMPONENT_WORK_POLICY_LAZY_RENDER" => Some(Self::LazyRender),
            "COMPONENT_WORK_POLICY_INTERACTION" => Some(Self::Interaction),
            "COMPONENT_WORK_POLICY_LAZY_RENDER_INTERACTION" => Some(Self::LazyRenderInteraction),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_valid(value: i32) -> bool {
        Self::try_from(value).is_ok()
    }
}

impl TryFrom<i32> for ComponentWorkPolicy {
    type Error = i32;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Eager),
            1 => Ok(Self::LazyHydration),
            2 => Ok(Self::LazyRender),
            3 => Ok(Self::Interaction),
            4 => Ok(Self::LazyRenderInteraction),
            other => Err(other),
        }
    }
}

impl From<ComponentWorkPolicy> for i32 {
    fn from(value: ComponentWorkPolicy) -> i32 {
        value as i32
    }
}

/// Build-wide initial-state behavior.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum InitialStateStrategy {
    /// Emit the complete state object. Used by default and non-WebUI plugins.
    #[default]
    Full = 0,
    /// Select state from reachable WebUI component surfaces.
    Components = 1,
}

impl InitialStateStrategy {
    #[must_use]
    pub const fn as_str_name(&self) -> &'static str {
        match self {
            Self::Full => "INITIAL_STATE_STRATEGY_FULL",
            Self::Components => "INITIAL_STATE_STRATEGY_COMPONENTS",
        }
    }

    #[must_use]
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "INITIAL_STATE_STRATEGY_FULL" => Some(Self::Full),
            "INITIAL_STATE_STRATEGY_COMPONENTS" => Some(Self::Components),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_valid(value: i32) -> bool {
        Self::try_from(value).is_ok()
    }
}

impl TryFrom<i32> for InitialStateStrategy {
    type Error = i32;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Full),
            1 => Ok(Self::Components),
            other => Err(other),
        }
    }
}

impl From<InitialStateStrategy> for i32 {
    fn from(value: InitialStateStrategy) -> i32 {
        value as i32
    }
}

/// Per-component state selection.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum StateProjectionMode {
    /// The component is known not to consume state through this channel.
    #[default]
    None = 0,
    /// Select the component's explicit sorted key list.
    Keys = 1,
    /// The complete surface is unknown, so preserve correctness with full state.
    All = 2,
}

impl StateProjectionMode {
    #[must_use]
    pub const fn as_str_name(&self) -> &'static str {
        match self {
            Self::None => "STATE_PROJECTION_MODE_NONE",
            Self::Keys => "STATE_PROJECTION_MODE_KEYS",
            Self::All => "STATE_PROJECTION_MODE_ALL",
        }
    }

    #[must_use]
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "STATE_PROJECTION_MODE_NONE" => Some(Self::None),
            "STATE_PROJECTION_MODE_KEYS" => Some(Self::Keys),
            "STATE_PROJECTION_MODE_ALL" => Some(Self::All),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_valid(value: i32) -> bool {
        Self::try_from(value).is_ok()
    }
}

impl TryFrom<i32> for StateProjectionMode {
    type Error = i32;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::None),
            1 => Ok(Self::Keys),
            2 => Ok(Self::All),
            other => Err(other),
        }
    }
}

impl From<StateProjectionMode> for i32 {
    fn from(value: StateProjectionMode) -> i32 {
        value as i32
    }
}

/// CSS delivery strategy chosen at build time.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum CssStrategy {
    #[default]
    Link = 0,
    Style = 1,
    Module = 2,
}

impl CssStrategy {
    #[must_use]
    pub const fn as_str_name(&self) -> &'static str {
        match self {
            Self::Link => "CSS_STRATEGY_LINK",
            Self::Style => "CSS_STRATEGY_STYLE",
            Self::Module => "CSS_STRATEGY_MODULE",
        }
    }

    #[must_use]
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "CSS_STRATEGY_LINK" => Some(Self::Link),
            "CSS_STRATEGY_STYLE" => Some(Self::Style),
            "CSS_STRATEGY_MODULE" => Some(Self::Module),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_valid(value: i32) -> bool {
        Self::try_from(value).is_ok()
    }

    /// Return the lowercase wire name the client runtime expects.
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Style => "style",
            Self::Module => "module",
        }
    }
}

impl TryFrom<i32> for CssStrategy {
    type Error = i32;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Link),
            1 => Ok(Self::Style),
            2 => Ok(Self::Module),
            other => Err(other),
        }
    }
}

impl From<CssStrategy> for i32 {
    fn from(value: CssStrategy) -> i32 {
        value as i32
    }
}

/// Virtualized `<for>` layout mode.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum VirtualMode {
    #[default]
    Fixed = 0,
    Measured = 1,
    Grid = 2,
}

impl VirtualMode {
    #[must_use]
    pub const fn as_str_name(&self) -> &'static str {
        match self {
            Self::Fixed => "VIRTUAL_MODE_FIXED",
            Self::Measured => "VIRTUAL_MODE_MEASURED",
            Self::Grid => "VIRTUAL_MODE_GRID",
        }
    }

    #[must_use]
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "VIRTUAL_MODE_FIXED" => Some(Self::Fixed),
            "VIRTUAL_MODE_MEASURED" => Some(Self::Measured),
            "VIRTUAL_MODE_GRID" => Some(Self::Grid),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_valid(value: i32) -> bool {
        Self::try_from(value).is_ok()
    }
}

impl TryFrom<i32> for VirtualMode {
    type Error = i32;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Fixed),
            1 => Ok(Self::Measured),
            2 => Ok(Self::Grid),
            other => Err(other),
        }
    }
}

impl From<VirtualMode> for i32 {
    fn from(value: VirtualMode) -> i32 {
        value as i32
    }
}

/// Virtualized `<for>` scroll anchoring edge.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum VirtualAnchor {
    #[default]
    Start = 0,
    End = 1,
}

impl VirtualAnchor {
    #[must_use]
    pub const fn as_str_name(&self) -> &'static str {
        match self {
            Self::Start => "VIRTUAL_ANCHOR_START",
            Self::End => "VIRTUAL_ANCHOR_END",
        }
    }

    #[must_use]
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "VIRTUAL_ANCHOR_START" => Some(Self::Start),
            "VIRTUAL_ANCHOR_END" => Some(Self::End),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_valid(value: i32) -> bool {
        Self::try_from(value).is_ok()
    }
}

impl TryFrom<i32> for VirtualAnchor {
    type Error = i32;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Start),
            1 => Ok(Self::End),
            other => Err(other),
        }
    }
}

impl From<VirtualAnchor> for i32 {
    fn from(value: VirtualAnchor) -> i32 {
        value as i32
    }
}

/// Host container classification proven at build time for inert spacer tags.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum VirtualContainerKind {
    #[default]
    VirtualContainerBlock = 0,
    VirtualContainerList = 1,
    VirtualContainerTableBody = 2,
    VirtualContainerGrid2d = 3,
}

impl VirtualContainerKind {
    #[must_use]
    pub const fn as_str_name(&self) -> &'static str {
        match self {
            Self::VirtualContainerBlock => "VIRTUAL_CONTAINER_BLOCK",
            Self::VirtualContainerList => "VIRTUAL_CONTAINER_LIST",
            Self::VirtualContainerTableBody => "VIRTUAL_CONTAINER_TABLE_BODY",
            Self::VirtualContainerGrid2d => "VIRTUAL_CONTAINER_GRID_2D",
        }
    }

    #[must_use]
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "VIRTUAL_CONTAINER_BLOCK" => Some(Self::VirtualContainerBlock),
            "VIRTUAL_CONTAINER_LIST" => Some(Self::VirtualContainerList),
            "VIRTUAL_CONTAINER_TABLE_BODY" => Some(Self::VirtualContainerTableBody),
            "VIRTUAL_CONTAINER_GRID_2D" => Some(Self::VirtualContainerGrid2d),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_valid(value: i32) -> bool {
        Self::try_from(value).is_ok()
    }
}

impl TryFrom<i32> for VirtualContainerKind {
    type Error = i32;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::VirtualContainerBlock),
            1 => Ok(Self::VirtualContainerList),
            2 => Ok(Self::VirtualContainerTableBody),
            3 => Ok(Self::VirtualContainerGrid2d),
            other => Err(other),
        }
    }
}

impl From<VirtualContainerKind> for i32 {
    fn from(value: VirtualContainerKind) -> i32 {
        value as i32
    }
}

/// Logical binary operator in template condition expressions.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum LogicalOperator {
    #[default]
    Unspecified = 0,
    And = 1,
    Or = 2,
}

impl LogicalOperator {
    #[must_use]
    pub const fn as_str_name(&self) -> &'static str {
        match self {
            Self::Unspecified => "LOGICAL_OPERATOR_UNSPECIFIED",
            Self::And => "AND",
            Self::Or => "OR",
        }
    }

    #[must_use]
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "LOGICAL_OPERATOR_UNSPECIFIED" => Some(Self::Unspecified),
            "AND" => Some(Self::And),
            "OR" => Some(Self::Or),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_valid(value: i32) -> bool {
        Self::try_from(value).is_ok()
    }
}

impl TryFrom<i32> for LogicalOperator {
    type Error = i32;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Unspecified),
            1 => Ok(Self::And),
            2 => Ok(Self::Or),
            other => Err(other),
        }
    }
}

impl From<LogicalOperator> for i32 {
    fn from(value: LogicalOperator) -> i32 {
        value as i32
    }
}

/// Comparison operator in template predicates.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[repr(i32)]
pub enum ComparisonOperator {
    #[default]
    Unspecified = 0,
    GreaterThan = 1,
    LessThan = 2,
    Equal = 3,
    NotEqual = 4,
    GreaterThanOrEqual = 5,
    LessThanOrEqual = 6,
}

impl ComparisonOperator {
    #[must_use]
    pub const fn as_str_name(&self) -> &'static str {
        match self {
            Self::Unspecified => "COMPARISON_OPERATOR_UNSPECIFIED",
            Self::GreaterThan => "GREATER_THAN",
            Self::LessThan => "LESS_THAN",
            Self::Equal => "EQUAL",
            Self::NotEqual => "NOT_EQUAL",
            Self::GreaterThanOrEqual => "GREATER_THAN_OR_EQUAL",
            Self::LessThanOrEqual => "LESS_THAN_OR_EQUAL",
        }
    }

    #[must_use]
    pub fn from_str_name(value: &str) -> Option<Self> {
        match value {
            "COMPARISON_OPERATOR_UNSPECIFIED" => Some(Self::Unspecified),
            "GREATER_THAN" => Some(Self::GreaterThan),
            "LESS_THAN" => Some(Self::LessThan),
            "EQUAL" => Some(Self::Equal),
            "NOT_EQUAL" => Some(Self::NotEqual),
            "GREATER_THAN_OR_EQUAL" => Some(Self::GreaterThanOrEqual),
            "LESS_THAN_OR_EQUAL" => Some(Self::LessThanOrEqual),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_valid(value: i32) -> bool {
        Self::try_from(value).is_ok()
    }
}

impl TryFrom<i32> for ComparisonOperator {
    type Error = i32;
    fn try_from(value: i32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Unspecified),
            1 => Ok(Self::GreaterThan),
            2 => Ok(Self::LessThan),
            3 => Ok(Self::Equal),
            4 => Ok(Self::NotEqual),
            5 => Ok(Self::GreaterThanOrEqual),
            6 => Ok(Self::LessThanOrEqual),
            other => Err(other),
        }
    }
}

impl From<ComparisonOperator> for i32 {
    fn from(value: ComparisonOperator) -> i32 {
        value as i32
    }
}
