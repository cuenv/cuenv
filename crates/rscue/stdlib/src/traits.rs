//! Trait-first standard library and universe builtin abstractions.

use std::fmt;
use std::ops::RangeInclusive;
use std::sync::{Arc, OnceLock};

use rscue_core::value::{
    BottomKind, MaterializedValue, ValidatorConstraint, ValidatorError, ValidatorFn, ValueView,
};
use rustc_hash::FxHashMap;

/// Execution behavior of a registered CUE builtin function.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum BuiltinMode {
    /// Pure value-returning function (e.g. `strings.ToTitle`, `math.Floor`).
    Value,
    /// Validator or dual-mode validator/predicate (e.g. `strings.MinRunes`, `list.UniqueItems`).
    Validator,
    /// Structural / evaluator-assisted builtin (e.g. `close`, `and`, `or`, `error`).
    Special,
}

/// Core trait implemented by every CUE universe and standard library builtin.
///
/// Extends [`rscue_core::value::ValidatorFn`] with package metadata, arity bounds,
/// and optional zero-argument bare validator projection (`net.IP`, `list.UniqueItems`).
pub trait BuiltinFn: ValidatorFn {
    /// Unqualified symbol name within the package (e.g. `"MinRunes"`, `"len"`).
    fn symbol_name(&self) -> &str;

    /// Canonical import path (`""` for universe builtins, `"strings"`, `"encoding/json"`, etc.).
    fn package_path(&self) -> &str;

    /// Execution mode of this builtin.
    fn mode(&self) -> BuiltinMode {
        BuiltinMode::Value
    }

    /// Inclusive `(min, max)` argument counts accepted by [`ValidatorFn::call`].
    fn arity(&self) -> (usize, usize);

    /// Returns a [`ValidatorConstraint`] when this builtin can be used bare
    /// without parentheses (e.g. `x: net.IP` or `xs: list.UniqueItems`).
    fn zero_arg_validator(&self) -> Option<Arc<dyn ValidatorConstraint>> {
        None
    }
}

/// Member exported by a [`StdlibPackage`].
#[derive(Clone, Debug)]
pub enum StdlibMember {
    /// Constant value (numeric constant, format layout string, namespace struct, etc.).
    Constant(MaterializedValue),
    /// Callable builtin function or validator constructor.
    Builtin(Arc<dyn BuiltinFn>),
}

impl StdlibMember {
    /// Returns the builtin handle if this member is a [`StdlibMember::Builtin`].
    #[inline]
    #[must_use]
    pub fn as_builtin(&self) -> Option<&Arc<dyn BuiltinFn>> {
        match self {
            Self::Builtin(b) => Some(b),
            Self::Constant(_) => None,
        }
    }

    /// Returns the constant value if this member is a [`StdlibMember::Constant`].
    #[inline]
    #[must_use]
    pub fn as_constant(&self) -> Option<&MaterializedValue> {
        match self {
            Self::Constant(v) => Some(v),
            Self::Builtin(_) => None,
        }
    }
}

/// A CUE standard library package (or `""` for universe builtins).
pub trait StdlibPackage: Send + Sync + fmt::Debug {
    /// Canonical import path (e.g. `"strings"`, `"encoding/json"`, or `""` for universe).
    fn import_path(&self) -> &str;

    /// Default unqualified package name (`"json"` for `"encoding/json"`, `""` for universe).
    fn default_name(&self) -> &str {
        let path = self.import_path();
        if path.is_empty() {
            ""
        } else {
            path.rsplit('/').next().unwrap_or(path)
        }
    }

    /// Looks up a symbol (constant or builtin) in this package.
    fn get(&self, name: &str) -> Option<&StdlibMember>;

    /// Looks up a builtin function by symbol name.
    fn get_builtin(&self, name: &str) -> Option<&Arc<dyn BuiltinFn>> {
        self.get(name).and_then(StdlibMember::as_builtin)
    }

    /// Looks up a constant value by symbol name.
    fn get_constant(&self, name: &str) -> Option<&MaterializedValue> {
        self.get(name).and_then(StdlibMember::as_constant)
    }

    /// Returns all symbol names exported by this package in insertion order.
    fn symbol_names(&self) -> Vec<&str>;

    /// Returns all `(name, member)` pairs exported by this package in insertion order.
    fn iter_members(&self) -> Vec<(&str, &StdlibMember)>;
}

/// Registry resolving universe builtins (`""`) and standard library packages.
pub trait StdlibRegistry: Send + Sync + fmt::Debug {
    /// Looks up a package by import path (`""` for universe builtins).
    fn get_package(&self, import_path: &str) -> Option<&dyn StdlibPackage>;

    /// Looks up a member by `(import_path, symbol_name)`.
    fn lookup(&self, import_path: &str, symbol_name: &str) -> Option<&StdlibMember> {
        self.get_package(import_path)?.get(symbol_name)
    }

    /// Looks up a builtin by `(import_path, symbol_name)`.
    fn lookup_builtin(&self, import_path: &str, symbol_name: &str) -> Option<&Arc<dyn BuiltinFn>> {
        self.get_package(import_path)?.get_builtin(symbol_name)
    }

    /// Looks up a constant by `(import_path, symbol_name)`.
    fn lookup_constant(&self, import_path: &str, symbol_name: &str) -> Option<&MaterializedValue> {
        self.get_package(import_path)?.get_constant(symbol_name)
    }

    /// Looks up a universe builtin (`""`, `symbol_name`).
    fn lookup_universe(&self, symbol_name: &str) -> Option<&StdlibMember> {
        self.lookup("", symbol_name)
    }

    /// Returns `true` if `import_path` is registered.
    fn has_package(&self, import_path: &str) -> bool {
        self.get_package(import_path).is_some()
    }

    /// Returns all registered import paths (including `""` for universe if registered).
    fn package_paths(&self) -> Vec<&str>;
}

/// Default [`StdlibPackage`] backed by [`FxHashMap`] for O(1) symbol lookup.
#[derive(Clone, Debug)]
pub struct DefaultStdlibPackage {
    import_path: String,
    members: FxHashMap<String, StdlibMember>,
    order: Vec<String>,
}

impl DefaultStdlibPackage {
    /// Creates an empty [`DefaultStdlibPackage`] for `import_path`.
    pub fn new(import_path: impl Into<String>) -> Self {
        Self {
            import_path: import_path.into(),
            members: FxHashMap::default(),
            order: Vec::new(),
        }
    }

    /// Inserts or replaces a constant member.
    pub fn insert_const(&mut self, name: impl Into<String>, value: MaterializedValue) {
        let name = name.into();
        if !self.members.contains_key(&name) {
            self.order.push(name.clone());
        }
        self.members.insert(name, StdlibMember::Constant(value));
    }

    /// Inserts or replaces a builtin member.
    pub fn insert_builtin(&mut self, builtin: Arc<dyn BuiltinFn>) {
        let name = builtin.symbol_name().to_string();
        if !self.members.contains_key(&name) {
            self.order.push(name.clone());
        }
        self.members.insert(name, StdlibMember::Builtin(builtin));
    }

    /// Builder helper to register a constant.
    #[must_use]
    pub fn with_const(mut self, name: impl Into<String>, value: MaterializedValue) -> Self {
        self.insert_const(name, value);
        self
    }

    /// Builder helper to register a builtin.
    #[must_use]
    pub fn with_builtin<B: BuiltinFn + 'static>(mut self, builtin: B) -> Self {
        self.insert_builtin(Arc::new(builtin));
        self
    }

    /// Builder helper to register a pure value-returning function.
    #[must_use]
    pub fn with_fn<F>(mut self, symbol: &'static str, arity: RangeInclusive<usize>, func: F) -> Self
    where
        F: Fn(&[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError>
            + Send
            + Sync
            + 'static,
    {
        let pkg = self.import_path.clone();
        self.insert_builtin(Arc::new(FnBuiltin::new(FnBuiltinNewArgs {
            package_path: pkg,
            symbol,
            mode: BuiltinMode::Value,
            arity: (*arity.start(), *arity.end()),
            func,
        })));
        self
    }

    /// Builder helper to register a special evaluator-assisted builtin.
    #[must_use]
    pub fn with_special<F>(
        mut self,
        symbol: &'static str,
        arity: RangeInclusive<usize>,
        func: F,
    ) -> Self
    where
        F: Fn(&[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError>
            + Send
            + Sync
            + 'static,
    {
        let pkg = self.import_path.clone();
        self.insert_builtin(Arc::new(FnBuiltin::new(FnBuiltinNewArgs {
            package_path: pkg,
            symbol,
            mode: BuiltinMode::Special,
            arity: (*arity.start(), *arity.end()),
            func,
        })));
        self
    }
}

impl StdlibPackage for DefaultStdlibPackage {
    #[inline]
    fn import_path(&self) -> &str {
        &self.import_path
    }

    #[inline]
    fn get(&self, name: &str) -> Option<&StdlibMember> {
        self.members.get(name)
    }

    fn symbol_names(&self) -> Vec<&str> {
        self.order.iter().map(String::as_str).collect()
    }

    fn iter_members(&self) -> Vec<(&str, &StdlibMember)> {
        self.order
            .iter()
            .filter_map(|k| self.members.get(k).map(|v| (k.as_str(), v)))
            .collect()
    }
}

#[derive(Clone)]
enum PackageSlot {
    Loaded(Arc<dyn StdlibPackage>),
    Lazy {
        build: fn() -> Arc<dyn StdlibPackage>,
        cell: OnceLock<Arc<dyn StdlibPackage>>,
    },
}

impl PackageSlot {
    #[inline]
    fn get(&self) -> &dyn StdlibPackage {
        match self {
            Self::Loaded(pkg) => pkg.as_ref(),
            Self::Lazy { build, cell } => cell.get_or_init(build).as_ref(),
        }
    }
}

impl fmt::Debug for PackageSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loaded(pkg) => f.debug_tuple("Loaded").field(pkg).finish(),
            Self::Lazy { cell, .. } => f
                .debug_struct("Lazy")
                .field("loaded", &cell.get().is_some())
                .finish(),
        }
    }
}

/// Default [`StdlibRegistry`] backed by [`FxHashMap`] for O(1) package & symbol lookup.
#[derive(Clone, Debug)]
pub struct DefaultStdlibRegistry {
    packages: FxHashMap<String, PackageSlot>,
    order: Vec<String>,
}

impl DefaultStdlibRegistry {
    /// Creates an empty [`DefaultStdlibRegistry`] without any pre-registered packages.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            packages: FxHashMap::default(),
            order: Vec::new(),
        }
    }

    /// Creates a [`DefaultStdlibRegistry`] pre-populated with universe builtins (`""`)
    /// and all standard library packages.
    #[must_use]
    pub fn new() -> Self {
        let mut reg = Self::empty();
        crate::pkg::register_all_packages(&mut reg);
        reg
    }

    /// Returns a process-shared [`DefaultStdlibRegistry`] initialized once on first use.
    pub fn shared() -> &'static Self {
        static SHARED: OnceLock<DefaultStdlibRegistry> = OnceLock::new();
        SHARED.get_or_init(Self::new)
    }

    /// Registers or replaces a [`StdlibPackage`].
    pub fn register_package<P: StdlibPackage + 'static>(&mut self, pkg: P) {
        self.register_arc(Arc::new(pkg));
    }

    /// Registers or replaces a shared [`StdlibPackage`].
    pub fn register_arc(&mut self, pkg: Arc<dyn StdlibPackage>) {
        let path = pkg.import_path().to_string();
        if !self.packages.contains_key(&path) {
            self.order.push(path.clone());
        }
        self.packages.insert(path, PackageSlot::Loaded(pkg));
    }

    /// Registers a lazily constructed [`StdlibPackage`] under `import_path`.
    pub fn register_lazy_package(
        &mut self,
        import_path: impl Into<String>,
        build: fn() -> Arc<dyn StdlibPackage>,
    ) {
        let path = import_path.into();
        if !self.packages.contains_key(&path) {
            self.order.push(path.clone());
        }
        self.packages.insert(
            path,
            PackageSlot::Lazy {
                build,
                cell: OnceLock::new(),
            },
        );
    }

    /// Returns the number of registered packages (including `""` universe if present).
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.packages.len()
    }

    /// Returns `true` if no packages are registered.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.packages.is_empty()
    }
}

impl Default for DefaultStdlibRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl StdlibRegistry for DefaultStdlibRegistry {
    #[inline]
    fn get_package(&self, import_path: &str) -> Option<&dyn StdlibPackage> {
        self.packages.get(import_path).map(PackageSlot::get)
    }

    #[inline]
    fn has_package(&self, import_path: &str) -> bool {
        self.packages.contains_key(import_path)
    }

    fn package_paths(&self) -> Vec<&str> {
        self.order.iter().map(String::as_str).collect()
    }
}

/// Formats a qualified builtin name (`"len"` for universe, `"pkg.Sym"` otherwise).
pub(crate) fn qualified_name(package_path: &str, symbol: &str) -> String {
    if package_path.is_empty() {
        symbol.to_string()
    } else {
        format!("{package_path}.{symbol}")
    }
}

/// Closure-backed [`BuiltinFn`] for value-returning and special builtins.
pub struct FnBuiltin<F> {
    qualified: String,
    package_path: String,
    symbol: &'static str,
    mode: BuiltinMode,
    arity: (usize, usize),
    func: F,
}

/// Arguments for [`new`].
pub struct FnBuiltinNewArgs<F, Impl0: Into<String>> {
    /// The `package_path` argument.
    pub package_path: Impl0,
    /// The `symbol` argument.
    pub symbol: &'static str,
    /// The `mode` argument.
    pub mode: BuiltinMode,
    /// The `arity` argument.
    pub arity: (usize, usize),
    /// The `func` argument.
    pub func: F,
}

impl<F> FnBuiltin<F> {
    /// Creates a new instance.
    pub fn new(
        FnBuiltinNewArgs {
            package_path,
            symbol,
            mode,
            arity,
            func,
        }: FnBuiltinNewArgs<F, impl Into<String>>,
    ) -> Self {
        let package_path = package_path.into();
        let qualified = qualified_name(&package_path, symbol);
        Self {
            qualified,
            package_path,
            symbol,
            mode,
            arity,
            func,
        }
    }
}

impl<F> fmt::Debug for FnBuiltin<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FnBuiltin")
            .field("name", &self.qualified)
            .field("mode", &self.mode)
            .field("arity", &self.arity)
            .finish_non_exhaustive()
    }
}

impl<F> ValidatorFn for FnBuiltin<F>
where
    F: Fn(&[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> + Send + Sync,
{
    #[inline]
    fn name(&self) -> &str {
        &self.qualified
    }

    fn call(&self, args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
        check_arity(&self.qualified, self.arity, args.len())?;
        (self.func)(args)
    }
}

impl<F> BuiltinFn for FnBuiltin<F>
where
    F: Fn(&[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> + Send + Sync,
{
    #[inline]
    fn symbol_name(&self) -> &str {
        self.symbol
    }

    #[inline]
    fn package_path(&self) -> &str {
        &self.package_path
    }

    #[inline]
    fn mode(&self) -> BuiltinMode {
        self.mode
    }

    #[inline]
    fn arity(&self) -> (usize, usize) {
        self.arity
    }
}

/// Zero-argument validator / 1-argument predicate builtin (e.g. `net.IP`, `list.UniqueItems`).
///
/// - `call(&[])` -> `MaterializedValue::Validator(...)`
/// - `call(&[v])` -> validates `v`; returns `Bool(true)` on pass, `Bool(false)` on bool-predicate rejection,
///   or `Err` if `error_on_fail` is true (e.g. `net.IP("bad")`, `uuid.Valid("bad")`).
/// - `as_validator(&[])` -> `Arc<dyn ValidatorConstraint>`
/// - `zero_arg_validator()` -> `Some(Arc<dyn ValidatorConstraint>)`
pub struct ZeroArgValidatorBuiltin<C> {
    qualified: String,
    package_path: String,
    symbol: &'static str,
    constraint: Arc<C>,
    /// If true, direct 1-arg call returns `Err` on validation failure instead of `Bool(false)`.
    /// Matches Go CUE (`net.IP("bad")` / `uuid.Valid("bad")` error vs `list.UniqueItems([1,1]) -> false`).
    error_on_direct_false: bool,
}

/// Arguments for [`new`].
pub struct ZeroArgValidatorBuiltinNewArgs<C, Impl0: Into<String>> {
    /// The `package_path` argument.
    pub package_path: Impl0,
    /// The `symbol` argument.
    pub symbol: &'static str,
    /// The `constraint` argument.
    pub constraint: C,
    /// The `error_on_direct_false` argument.
    pub error_on_direct_false: bool,
}

impl<C> ZeroArgValidatorBuiltin<C> {
    /// Creates a new instance.
    pub fn new(
        ZeroArgValidatorBuiltinNewArgs {
            package_path,
            symbol,
            constraint,
            error_on_direct_false,
        }: ZeroArgValidatorBuiltinNewArgs<C, impl Into<String>>,
    ) -> Self {
        let package_path = package_path.into();
        let qualified = qualified_name(&package_path, symbol);
        Self {
            qualified,
            package_path,
            symbol,
            constraint: Arc::new(constraint),
            error_on_direct_false,
        }
    }
}

impl<C: fmt::Debug> fmt::Debug for ZeroArgValidatorBuiltin<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ZeroArgValidatorBuiltin")
            .field("name", &self.qualified)
            .finish_non_exhaustive()
    }
}

impl<C: ValidatorConstraint + 'static> ValidatorFn for ZeroArgValidatorBuiltin<C> {
    #[inline]
    fn name(&self) -> &str {
        &self.qualified
    }

    fn call(&self, args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
        match args {
            [] => Ok(MaterializedValue::Validator(
                Arc::clone(&self.constraint) as Arc<dyn ValidatorConstraint>
            )),
            [val] => match self.constraint.validate(*val) {
                Ok(()) => Ok(MaterializedValue::Bool(Some(true))),
                Err(err) if err.kind != BottomKind::Conflict || self.error_on_direct_false => {
                    Err(err)
                }
                Err(_) => Ok(MaterializedValue::Bool(Some(false))),
            },
            _ => Err(ValidatorError::new(
                BottomKind::EvalError,
                format!(
                    "expected 0 or 1 arguments in call to {}, got {}",
                    self.qualified,
                    args.len()
                ),
            )),
        }
    }

    fn as_validator(
        &self,
        args: &[&dyn ValueView],
    ) -> Result<Arc<dyn ValidatorConstraint>, ValidatorError> {
        if !args.is_empty() {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!(
                    "expected 0 arguments for validator {}, got {}",
                    self.qualified,
                    args.len()
                ),
            ));
        }
        Ok(Arc::clone(&self.constraint) as Arc<dyn ValidatorConstraint>)
    }
}

impl<C: ValidatorConstraint + 'static> BuiltinFn for ZeroArgValidatorBuiltin<C> {
    #[inline]
    fn symbol_name(&self) -> &str {
        self.symbol
    }

    #[inline]
    fn package_path(&self) -> &str {
        &self.package_path
    }

    #[inline]
    fn mode(&self) -> BuiltinMode {
        BuiltinMode::Validator
    }

    #[inline]
    fn arity(&self) -> (usize, usize) {
        (0, 1)
    }

    fn zero_arg_validator(&self) -> Option<Arc<dyn ValidatorConstraint>> {
        Some(Arc::clone(&self.constraint) as Arc<dyn ValidatorConstraint>)
    }
}

/// Curried `K`-arg validator / `(K+1)`-arg predicate builtin
/// (e.g. `strings.MinRunes(n)` / `strings.MinRunes(s, n)`).
///
/// - When called with `K` constraint args, returns `MaterializedValue::Validator(...)`.
/// - When called with `K+1` args `(target, constraint_args...)`, validates `target`
///   and returns `Bool(true)` on pass, or `Bool(false)` / `Err` according to `error_on_direct_false`.
pub struct ParameterizedValidatorBuiltin<F> {
    qualified: String,
    package_path: String,
    symbol: &'static str,
    constraint_arity: usize,
    factory: F,
    error_on_direct_false: bool,
}

/// Arguments for [`new`].
pub struct ParameterizedValidatorBuiltinNewArgs<F, Impl0: Into<String>>
where
    F: Fn(&[&dyn ValueView]) -> Result<Arc<dyn ValidatorConstraint>, ValidatorError> + Send + Sync,
{
    /// The `package_path` argument.
    pub package_path: Impl0,
    /// The `symbol` argument.
    pub symbol: &'static str,
    /// The `constraint_arity` argument.
    pub constraint_arity: usize,
    /// The `error_on_direct_false` argument.
    pub error_on_direct_false: bool,
    /// The `factory` argument.
    pub factory: F,
}

impl<F> ParameterizedValidatorBuiltin<F>
where
    F: Fn(&[&dyn ValueView]) -> Result<Arc<dyn ValidatorConstraint>, ValidatorError> + Send + Sync,
{
    /// Creates a new instance.
    pub fn new(
        ParameterizedValidatorBuiltinNewArgs {
            package_path,
            symbol,
            constraint_arity,
            error_on_direct_false,
            factory,
        }: ParameterizedValidatorBuiltinNewArgs<F, impl Into<String>>,
    ) -> Self {
        let package_path = package_path.into();
        let qualified = qualified_name(&package_path, symbol);
        Self {
            qualified,
            package_path,
            symbol,
            constraint_arity,
            factory,
            error_on_direct_false,
        }
    }
}

impl<F> fmt::Debug for ParameterizedValidatorBuiltin<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParameterizedValidatorBuiltin")
            .field("name", &self.qualified)
            .field("constraint_arity", &self.constraint_arity)
            .finish_non_exhaustive()
    }
}

impl<F> ValidatorFn for ParameterizedValidatorBuiltin<F>
where
    F: Fn(&[&dyn ValueView]) -> Result<Arc<dyn ValidatorConstraint>, ValidatorError> + Send + Sync,
{
    #[inline]
    fn name(&self) -> &str {
        &self.qualified
    }

    fn call(&self, args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
        if args.len() == self.constraint_arity {
            let constraint = (self.factory)(args)?;
            Ok(MaterializedValue::Validator(constraint))
        } else if args.len() == self.constraint_arity + 1 {
            let target = args[0];
            let constraint = (self.factory)(&args[1..])?;
            match constraint.validate(target) {
                Ok(()) => Ok(MaterializedValue::Bool(Some(true))),
                Err(err) if err.kind != BottomKind::Conflict || self.error_on_direct_false => {
                    Err(err)
                }
                Err(_) => Ok(MaterializedValue::Bool(Some(false))),
            }
        } else {
            Err(ValidatorError::new(
                BottomKind::EvalError,
                format!(
                    "expected {} or {} arguments in call to {}, got {}",
                    self.constraint_arity,
                    self.constraint_arity + 1,
                    self.qualified,
                    args.len()
                ),
            ))
        }
    }

    fn as_validator(
        &self,
        args: &[&dyn ValueView],
    ) -> Result<Arc<dyn ValidatorConstraint>, ValidatorError> {
        if args.len() != self.constraint_arity {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!(
                    "expected {} arguments for validator {}, got {}",
                    self.constraint_arity,
                    self.qualified,
                    args.len()
                ),
            ));
        }
        (self.factory)(args)
    }
}

impl<F> BuiltinFn for ParameterizedValidatorBuiltin<F>
where
    F: Fn(&[&dyn ValueView]) -> Result<Arc<dyn ValidatorConstraint>, ValidatorError> + Send + Sync,
{
    #[inline]
    fn symbol_name(&self) -> &str {
        self.symbol
    }

    #[inline]
    fn package_path(&self) -> &str {
        &self.package_path
    }

    #[inline]
    fn mode(&self) -> BuiltinMode {
        BuiltinMode::Validator
    }

    #[inline]
    fn arity(&self) -> (usize, usize) {
        (self.constraint_arity, self.constraint_arity + 1)
    }
}

#[inline]
pub(crate) fn check_arity(
    name: &str,
    (min, max): (usize, usize),
    got: usize,
) -> Result<(), ValidatorError> {
    if got < min || got > max {
        let expected = if min == max {
            format!("{min}")
        } else {
            format!("{min}..={max}")
        };
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("wrong number of arguments in call to {name}: expected {expected}, got {got}"),
        ));
    }
    Ok(())
}
