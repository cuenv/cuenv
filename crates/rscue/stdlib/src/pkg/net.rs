//! CUE `"net"` standard library package.

use std::cmp::Ordering;
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;

use num_bigint::BigInt;
use num_traits::Signed;
use rscue_core::value::{
    BottomKind, DisjunctionVariant, MaterializedList, MaterializedStruct, MaterializedValue,
    ValidatorConstraint, ValidatorError, ValueKind, ValueView,
};

use crate::helpers::{
    check_not_bottom, is_incomplete_kind, require_bytes_or_str, require_closed_list, require_i64,
    require_int, require_str, unwrap_default,
};
use crate::traits::{
    DefaultStdlibPackage, ParameterizedValidatorBuiltin, ParameterizedValidatorBuiltinNewArgs,
    StdlibPackage, ZeroArgValidatorBuiltin, ZeroArgValidatorBuiltinNewArgs,
};

/// Builds the `"net"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    let ip_type = MaterializedValue::disjunction(vec![
        DisjunctionVariant {
            is_default: false,
            value: MaterializedValue::String(None),
        },
        DisjunctionVariant {
            is_default: false,
            value: MaterializedValue::Bytes(None),
        },
        DisjunctionVariant {
            is_default: false,
            value: MaterializedValue::List(MaterializedList::open(
                Vec::new(),
                Some(MaterializedValue::Int(None)),
            )),
        },
    ]);
    let cidr_type = MaterializedValue::disjunction(vec![
        DisjunctionVariant {
            is_default: false,
            value: MaterializedValue::String(None),
        },
        DisjunctionVariant {
            is_default: false,
            value: MaterializedValue::Bytes(None),
        },
    ]);

    DefaultStdlibPackage::new("net")
        .with_const("IPv4len", MaterializedValue::int(4))
        .with_const("IPv6len", MaterializedValue::int(16))
        .with_const("#IP", ip_type)
        .with_const("#CIDR", cidr_type)
        .with_fn("SplitHostPort", 1..=1, split_host_port)
        .with_fn("JoinHostPort", 2..=2, join_host_port)
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "FQDN",
                constraint: FqdnValidator { abs_only: false },
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "AbsDomain",
                constraint: FqdnValidator { abs_only: true },
                error_on_direct_false: false,
            },
        ))
        .with_fn("ParseIP", 1..=1, parse_ip_fn)
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "IP",
                constraint: IpKindValidator::Ip,
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "IPv4",
                constraint: IpKindValidator::Ipv4,
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "IPv6",
                constraint: IpKindValidator::Ipv6,
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "IPCIDR",
                constraint: IpCidrValidator,
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "LoopbackIP",
                constraint: IpKindValidator::Loopback,
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "MulticastIP",
                constraint: IpKindValidator::Multicast,
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "InterfaceLocalMulticastIP",
                constraint: IpKindValidator::InterfaceLocalMulticast,
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "LinkLocalMulticastIP",
                constraint: IpKindValidator::LinkLocalMulticast,
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "LinkLocalUnicastIP",
                constraint: IpKindValidator::LinkLocalUnicast,
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "GlobalUnicastIP",
                constraint: IpKindValidator::GlobalUnicast,
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "UnspecifiedIP",
                constraint: IpKindValidator::Unspecified,
                error_on_direct_false: false,
            },
        ))
        .with_fn("ToIP4", 1..=1, to_ip4)
        .with_fn("ToIP16", 1..=1, to_ip16)
        .with_fn("IPString", 1..=1, ip_string)
        .with_fn("AddIP", 2..=2, add_ip)
        .with_fn("AddIPCIDR", 2..=2, add_ip_cidr)
        .with_fn("ParseCIDR", 1..=1, parse_cidr)
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "InCIDR",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let cidr = net_get_cidr(args[0])?;
                    Ok(Arc::new(InCidrValidator { cidr }))
                },
            },
        ))
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "MaxIP",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let bound = net_get_ip(args[0])?;
                    Ok(Arc::new(IpBoundValidator {
                        is_min: false,
                        bound,
                    }))
                },
            },
        ))
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "MinIP",
                constraint_arity: 1,
                error_on_direct_false: false,
                factory: |args| {
                    let bound = net_get_ip(args[0])?;
                    Ok(Arc::new(IpBoundValidator {
                        is_min: true,
                        bound,
                    }))
                },
            },
        ))
        .with_fn("CompareIP", 2..=2, compare_ip_fn)
        .with_fn("PathEscape", 1..=1, path_escape)
        .with_fn("PathUnescape", 1..=1, path_unescape)
        .with_fn("QueryEscape", 1..=1, query_escape)
        .with_fn("QueryUnescape", 1..=1, query_unescape)
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "URL",
                constraint: UrlValidator { abs_only: false },
                error_on_direct_false: false,
            },
        ))
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "net",
                symbol: "AbsURL",
                constraint: UrlValidator { abs_only: true },
                error_on_direct_false: false,
            },
        ))
}

#[derive(Copy, Clone, Debug)]
enum IpKindValidator {
    Ip,
    Ipv4,
    Ipv6,
    Loopback,
    Multicast,
    InterfaceLocalMulticast,
    LinkLocalMulticast,
    LinkLocalUnicast,
    GlobalUnicast,
    Unspecified,
}

impl ValidatorConstraint for IpKindValidator {
    fn name(&self) -> &str {
        match self {
            Self::Ip => "net.IP",
            Self::Ipv4 => "net.IPv4",
            Self::Ipv6 => "net.IPv6",
            Self::Loopback => "net.LoopbackIP",
            Self::Multicast => "net.MulticastIP",
            Self::InterfaceLocalMulticast => "net.InterfaceLocalMulticastIP",
            Self::LinkLocalMulticast => "net.LinkLocalMulticastIP",
            Self::LinkLocalUnicast => "net.LinkLocalUnicastIP",
            Self::GlobalUnicast => "net.GlobalUnicastIP",
            Self::Unspecified => "net.UnspecifiedIP",
        }
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let ip = net_get_ip(value)?;
        let ok = match self {
            Self::Ip => true,
            Self::Ipv4 => matches!(ip, IpAddr::V4(_)),
            Self::Ipv6 => matches!(ip, IpAddr::V6(_)),
            Self::Loopback => ip.is_loopback(),
            Self::Multicast => ip.is_multicast(),
            Self::InterfaceLocalMulticast => match ip {
                IpAddr::V6(v6) => (v6.segments()[0] & 0xff0f) == 0xff01,
                IpAddr::V4(_) => false,
            },
            Self::LinkLocalMulticast => match ip {
                IpAddr::V4(v4) => {
                    let o = v4.octets();
                    o[0] == 224 && o[1] == 0 && o[2] == 0
                }
                IpAddr::V6(v6) => (v6.segments()[0] & 0xff0f) == 0xff02,
            },
            Self::LinkLocalUnicast => match ip {
                IpAddr::V4(v4) => v4.is_link_local(),
                IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) == 0xfe80,
            },
            Self::GlobalUnicast => match ip {
                IpAddr::V4(v4) => {
                    !v4.is_unspecified()
                        && !v4.is_loopback()
                        && !v4.is_multicast()
                        && !v4.is_link_local()
                        && !v4.is_broadcast()
                }
                IpAddr::V6(v6) => {
                    !v6.is_unspecified()
                        && !v6.is_loopback()
                        && !v6.is_multicast()
                        && (v6.segments()[0] & 0xffc0) != 0xfe80
                }
            },
            Self::Unspecified => ip.is_unspecified(),
        };
        if ok {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "IP {ip} does not satisfy {}",
                self.name()
            )))
        }
    }

    fn describe(&self) -> String {
        format!("{}()", self.name())
    }
}

#[derive(Debug)]
struct IpCidrValidator;

impl ValidatorConstraint for IpCidrValidator {
    fn name(&self) -> &str {
        "net.IPCIDR"
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        net_get_cidr(value).map(|_| ())
    }

    fn describe(&self) -> String {
        "net.IPCIDR()".to_string()
    }
}

#[derive(Debug)]
struct InCidrValidator {
    cidr: CidrPrefix,
}

impl ValidatorConstraint for InCidrValidator {
    fn name(&self) -> &str {
        "net.InCIDR"
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let ip = net_get_ip(value)?;
        if self.cidr.contains(ip) {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "IP {ip} is not in CIDR {}",
                self.cidr.format()
            )))
        }
    }

    fn describe(&self) -> String {
        format!("net.InCIDR({:?})", self.cidr.format())
    }
}

#[derive(Debug)]
struct IpBoundValidator {
    is_min: bool,
    bound: IpAddr,
}

impl ValidatorConstraint for IpBoundValidator {
    fn name(&self) -> &str {
        if self.is_min {
            "net.MinIP"
        } else {
            "net.MaxIP"
        }
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let ip = net_get_ip(value)?;
        let ord = cmp_ip(ip, self.bound);
        let ok = if self.is_min {
            ord != Ordering::Less
        } else {
            ord != Ordering::Greater
        };
        if ok {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "IP {ip} violates {}({})",
                self.name(),
                self.bound
            )))
        }
    }

    fn describe(&self) -> String {
        format!("{}({})", self.name(), self.bound)
    }
}

#[derive(Debug)]
struct FqdnValidator {
    abs_only: bool,
}

impl ValidatorConstraint for FqdnValidator {
    fn name(&self) -> &str {
        if self.abs_only {
            "net.AbsDomain"
        } else {
            "net.FQDN"
        }
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let s = require_str(value, self.name())?;
        let ok = if self.abs_only {
            s.ends_with('.') && is_valid_fqdn(s)
        } else {
            is_valid_fqdn(s)
        };
        if ok {
            Ok(())
        } else {
            Err(ValidatorError::conflict(format!(
                "{s:?} is not a valid {}",
                if self.abs_only {
                    "absolute domain"
                } else {
                    "FQDN"
                }
            )))
        }
    }

    fn describe(&self) -> String {
        format!("{}()", self.name())
    }
}

fn is_valid_fqdn(s: &str) -> bool {
    if !s.is_ascii() {
        return false;
    }
    let stripped = s.strip_suffix('.').unwrap_or(s);
    if stripped.is_empty() || stripped.len() > 253 {
        return false;
    }
    for label in stripped.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let b = label.as_bytes();
        if b[0] == b'-' || b[b.len() - 1] == b'-' {
            return false;
        }
        if !b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-') {
            return false;
        }
    }
    true
}

#[derive(Debug)]
struct UrlValidator {
    abs_only: bool,
}

impl ValidatorConstraint for UrlValidator {
    fn name(&self) -> &str {
        if self.abs_only {
            "net.AbsURL"
        } else {
            "net.URL"
        }
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let s = require_str(value, self.name())?;
        validate_url(
            s,
            if self.abs_only {
                AbsOnly::Yes
            } else {
                AbsOnly::No
            },
        )
    }

    fn describe(&self) -> String {
        format!("{}()", self.name())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AbsOnly {
    Yes,
    No,
}

fn validate_url(s: &str, abs_only: AbsOnly) -> Result<(), ValidatorError> {
    let abs_only = matches!(abs_only, AbsOnly::Yes);
    if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("invalid control character in URL {s:?}"),
        ));
    }
    // Check scheme per RFC 3986 (`scheme ":"`)
    let mut has_scheme = false;
    let before_delim = s.split(['?', '#']).next().unwrap_or(s);
    if let Some((scheme, _rest)) = before_delim.split_once(':')
        && !scheme.contains('/')
        && !scheme.is_empty()
    {
        let sb = scheme.as_bytes();
        let valid_scheme = sb[0].is_ascii_alphabetic()
            && sb[1..]
                .iter()
                .all(|&c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'));
        if !valid_scheme {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("invalid URL scheme in {s:?}"),
            ));
        }
        has_scheme = true;
    }
    if abs_only && !has_scheme {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "URL is not absolute",
        ));
    }
    // Validate any `%XX` escape sequences in path/query
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return Err(ValidatorError::new(
                    BottomKind::EvalError,
                    format!("invalid URL escape in {s:?}"),
                ));
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    Ok(())
}

#[expect(
    clippy::expect_used,
    reason = "invariant checked by the surrounding code; the message names it"
)]
fn net_get_ip(v: &dyn ValueView) -> Result<IpAddr, ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    match v.kind() {
        ValueKind::String => {
            let s = require_str(v, "net IP")?;
            s.parse::<IpAddr>().map_err(|_| {
                ValidatorError::new(
                    BottomKind::EvalError,
                    format!("ParseAddr({s:?}): unable to parse IP"),
                )
            })
        }
        ValueKind::Bytes => {
            let b = require_bytes_or_str(v, "net IP")?;
            let s = std::str::from_utf8(b).map_err(|_| {
                ValidatorError::new(BottomKind::EvalError, "invalid UTF-8 IP bytes")
            })?;
            s.parse::<IpAddr>().map_err(|_| {
                ValidatorError::new(
                    BottomKind::EvalError,
                    format!("ParseAddr({s:?}): unable to parse IP"),
                )
            })
        }
        ValueKind::List => {
            let elems = require_closed_list(v, "net IP list")?;
            let mut octets = Vec::with_capacity(elems.len());
            for (idx, elem) in elems.into_iter().enumerate() {
                let n = require_i64(elem, &format!("net IP[{idx}]"))?;
                if !(0..=255).contains(&n) {
                    return Err(ValidatorError::new(
                        BottomKind::EvalError,
                        format!("invalid IP byte value {n}"),
                    ));
                }
                octets.push(u8::try_from(n).unwrap_or(0));
            }
            match octets.len() {
                4 => Ok(IpAddr::V4(Ipv4Addr::new(
                    octets[0], octets[1], octets[2], octets[3],
                ))),
                16 => {
                    let arr: [u8; 16] = octets.try_into().expect("16 bytes");
                    Ok(IpAddr::V6(Ipv6Addr::from(arr)))
                }
                other => Err(ValidatorError::new(
                    BottomKind::EvalError,
                    format!("invalid IP length {other}"),
                )),
            }
        }
        k if is_incomplete_kind(k) => Err(ValidatorError::incomplete("incomplete IP value")),
        k => Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("invalid type {k:?} for IP address"),
        )),
    }
}

#[derive(Copy, Clone, Debug)]
struct CidrPrefix {
    addr: IpAddr,
    bits: u8,
}

impl CidrPrefix {
    fn parse(s: &str) -> Result<Self, ValidatorError> {
        let (ip_s, mask_s) = s.split_once('/').ok_or_else(|| {
            ValidatorError::new(
                BottomKind::EvalError,
                format!("netip.ParsePrefix({s:?}): no '/'"),
            )
        })?;
        let addr: IpAddr = ip_s.parse().map_err(|_| {
            ValidatorError::new(
                BottomKind::EvalError,
                format!("netip.ParsePrefix({s:?}): invalid IP"),
            )
        })?;
        let bits: u8 = mask_s.parse().map_err(|_| {
            ValidatorError::new(
                BottomKind::EvalError,
                format!("netip.ParsePrefix({s:?}): invalid prefix length"),
            )
        })?;
        let max_bits = match addr {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        if bits > max_bits {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("netip.ParsePrefix({s:?}): prefix length {bits} > {max_bits}"),
            ));
        }
        Ok(Self { addr, bits })
    }

    fn masked_addr(self) -> IpAddr {
        match self.addr {
            IpAddr::V4(v4) => {
                let mask = if self.bits == 0 {
                    0u32
                } else {
                    !0u32 << (32 - self.bits)
                };
                IpAddr::V4(Ipv4Addr::from(u32::from(v4) & mask))
            }
            IpAddr::V6(v6) => {
                let mask = if self.bits == 0 {
                    0u128
                } else {
                    !0u128 << (128 - self.bits)
                };
                IpAddr::V6(Ipv6Addr::from(u128::from(v6) & mask))
            }
        }
    }

    fn contains(self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(cand)) => {
                let mask = if self.bits == 0 {
                    0u32
                } else {
                    !0u32 << (32 - self.bits)
                };
                (u32::from(net) & mask) == (u32::from(cand) & mask)
            }
            (IpAddr::V6(net), IpAddr::V6(cand)) => {
                let mask = if self.bits == 0 {
                    0u128
                } else {
                    !0u128 << (128 - self.bits)
                };
                (u128::from(net) & mask) == (u128::from(cand) & mask)
            }
            _ => false,
        }
    }

    fn format(self) -> String {
        format!("{}/{}", self.addr, self.bits)
    }
}

fn net_get_cidr(v: &dyn ValueView) -> Result<CidrPrefix, ValidatorError> {
    let v = unwrap_default(v);
    check_not_bottom(v)?;
    match v.kind() {
        ValueKind::String | ValueKind::Bytes => {
            let b = require_bytes_or_str(v, "net CIDR")?;
            let s = std::str::from_utf8(b).map_err(|_| {
                ValidatorError::new(BottomKind::EvalError, "invalid UTF-8 CIDR bytes")
            })?;
            CidrPrefix::parse(s)
        }
        k if is_incomplete_kind(k) => Err(ValidatorError::incomplete("incomplete CIDR value")),
        k => Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("invalid type {k:?} for IP CIDR"),
        )),
    }
}

fn cmp_ip(a: IpAddr, b: IpAddr) -> Ordering {
    match (a, b) {
        (IpAddr::V4(x), IpAddr::V4(y)) => x.octets().cmp(&y.octets()),
        (IpAddr::V6(x), IpAddr::V6(y)) => x.octets().cmp(&y.octets()),
        (IpAddr::V4(_), IpAddr::V6(_)) => Ordering::Less,
        (IpAddr::V6(_), IpAddr::V4(_)) => Ordering::Greater,
    }
}

fn ip_bytes_list(bytes: &[u8]) -> MaterializedValue {
    let elems = bytes
        .iter()
        .map(|&b| MaterializedValue::int(i64::from(b)))
        .collect();
    MaterializedValue::List(MaterializedList::closed(elems))
}

fn parse_ip_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "net.ParseIP")?;
    let ip: IpAddr = s.parse().map_err(|_| {
        ValidatorError::new(BottomKind::EvalError, format!("invalid IP address {s:?}"))
    })?;
    match ip {
        IpAddr::V4(v4) => Ok(ip_bytes_list(&v4.octets())),
        IpAddr::V6(v6) => Ok(ip_bytes_list(&v6.octets())),
    }
}

fn to_ip4(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let ip = net_get_ip(args[0])?;
    match ip {
        IpAddr::V4(v4) => Ok(ip_bytes_list(&v4.octets())),
        IpAddr::V6(v6) => Err(ValidatorError::new(
            BottomKind::EvalError,
            format!("cannot convert {v6:?} to IPv4"),
        )),
    }
}

fn to_ip16(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let ip = net_get_ip(args[0])?;
    let v6 = match ip {
        IpAddr::V4(v4) => v4.to_ipv6_mapped(),
        IpAddr::V6(v6) => v6,
    };
    Ok(ip_bytes_list(&v6.octets()))
}

fn ip_string(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let ip = net_get_ip(args[0])?;
    Ok(MaterializedValue::string(ip.to_string()))
}

fn add_ip_offset(ip: IpAddr, offset: &BigInt) -> Result<IpAddr, ValidatorError> {
    let cur = match ip {
        IpAddr::V4(v4) => BigInt::from(u32::from(v4)),
        IpAddr::V6(v6) => BigInt::from(u128::from(v6)),
    };
    let next = cur + offset;
    if next.is_negative() {
        return Err(ValidatorError::new(
            BottomKind::EvalError,
            "IP address arithmetic resulted in out-of-range address (underflow)",
        ));
    }
    match ip {
        IpAddr::V4(_) => {
            let val = u32::try_from(&next).map_err(|_| {
                ValidatorError::new(
                    BottomKind::EvalError,
                    "IP address arithmetic resulted in out-of-range address (overflow)",
                )
            })?;
            Ok(IpAddr::V4(Ipv4Addr::from(val)))
        }
        IpAddr::V6(_) => {
            let val = u128::try_from(&next).map_err(|_| {
                ValidatorError::new(
                    BottomKind::EvalError,
                    "IP address arithmetic resulted in out-of-range address (overflow)",
                )
            })?;
            Ok(IpAddr::V6(Ipv6Addr::from(val)))
        }
    }
}

fn add_ip(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let offset = require_int(args[1], "net.AddIP offset")?.as_bigint();
    if let Ok(cidr) = net_get_cidr(args[0]) {
        let next = add_ip_offset(cidr.addr, offset.as_ref())?;
        return Ok(MaterializedValue::string(format!("{next}/{}", cidr.bits)));
    }
    let ip = net_get_ip(args[0])?;
    let next = add_ip_offset(ip, offset.as_ref())?;
    Ok(MaterializedValue::string(next.to_string()))
}

fn add_ip_cidr(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let cidr = net_get_cidr(args[0])?;
    let offset = require_int(args[1], "net.AddIPCIDR offset")?.as_bigint();
    let max_bits = match cidr.addr {
        IpAddr::V4(_) => 32u8,
        IpAddr::V6(_) => 128u8,
    };
    let shift = (max_bits - cidr.bits) as usize;
    let shifted = offset.as_ref() << shift;
    let next = add_ip_offset(cidr.addr, &shifted)?;
    Ok(MaterializedValue::string(format!("{next}/{}", cidr.bits)))
}

fn parse_cidr(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "net.ParseCIDR")?;
    let cidr = CidrPrefix::parse(s)?;
    let net_addr = cidr.masked_addr();
    let mut st = MaterializedStruct::new();
    match net_addr {
        IpAddr::V4(v4) => {
            let mask_u32 = if cidr.bits == 0 {
                0u32
            } else {
                !0u32 << (32 - cidr.bits)
            };
            let mask_ip = Ipv4Addr::from(mask_u32);
            let bcast_ip = Ipv4Addr::from(u32::from(v4) | !mask_u32);
            st = st
                .with_field(
                    "prefix_mask",
                    MaterializedValue::string(mask_ip.to_string()),
                )
                .with_field("prefix_len", MaterializedValue::int(i64::from(cidr.bits)))
                .with_field("prefix_addr", MaterializedValue::string(v4.to_string()))
                .with_field(
                    "broadcast_addr",
                    MaterializedValue::string(bcast_ip.to_string()),
                );
        }
        IpAddr::V6(v6) => {
            let mask_u128 = if cidr.bits == 0 {
                0u128
            } else {
                !0u128 << (128 - cidr.bits)
            };
            let mask_ip = Ipv6Addr::from(mask_u128);
            st = st
                .with_field(
                    "prefix_mask",
                    MaterializedValue::string(mask_ip.to_string()),
                )
                .with_field("prefix_len", MaterializedValue::int(i64::from(cidr.bits)))
                .with_field("prefix_addr", MaterializedValue::string(v6.to_string()));
        }
    }
    Ok(MaterializedValue::Struct(st))
}

fn compare_ip_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let a = net_get_ip(args[0])?;
    let b = net_get_ip(args[1])?;
    let res = match cmp_ip(a, b) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    };
    Ok(MaterializedValue::int(res))
}

fn split_host_port(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "net.SplitHostPort")?;
    let colon = s.rfind(':').ok_or_else(|| {
        ValidatorError::new(
            BottomKind::EvalError,
            format!("address {s}: missing port in address"),
        )
    })?;
    let host_part = &s[..colon];
    let port_part = &s[colon + 1..];
    let host = if let Some(inner) = host_part.strip_prefix('[') {
        let end = inner.find(']').ok_or_else(|| {
            ValidatorError::new(
                BottomKind::EvalError,
                format!("address {s}: missing ']' in address"),
            )
        })?;
        if end + 1 != inner.len() {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("address {s}: unexpected text after ']'"),
            ));
        }
        &inner[..end]
    } else {
        if host_part.contains(['[', ']', ':']) {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("address {s}: too many colons in address"),
            ));
        }
        host_part
    };
    Ok(MaterializedValue::List(MaterializedList::closed(vec![
        MaterializedValue::string(host),
        MaterializedValue::string(port_part),
    ])))
}

fn join_host_port(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let h_view = unwrap_default(args[0]);
    check_not_bottom(h_view)?;
    let host_str = match h_view.kind() {
        ValueKind::List => net_get_ip(h_view)?.to_string(),
        ValueKind::Bytes | ValueKind::String => {
            let b = require_bytes_or_str(h_view, "net.JoinHostPort host")?;
            std::str::from_utf8(b)
                .map_err(|_| ValidatorError::new(BottomKind::EvalError, "invalid UTF-8 host"))?
                .to_string()
        }
        k if is_incomplete_kind(k) => {
            return Err(ValidatorError::incomplete(
                "incomplete host in JoinHostPort",
            ));
        }
        k => {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("invalid host kind {k:?}"),
            ));
        }
    };

    let p_view = unwrap_default(args[1]);
    check_not_bottom(p_view)?;
    let port_str = match p_view.kind() {
        ValueKind::String | ValueKind::Bytes => {
            let b = require_bytes_or_str(p_view, "net.JoinHostPort port")?;
            std::str::from_utf8(b)
                .map_err(|_| ValidatorError::new(BottomKind::EvalError, "invalid UTF-8 port"))?
                .to_string()
        }
        ValueKind::Int => require_i64(p_view, "net.JoinHostPort port")?.to_string(),
        k if is_incomplete_kind(k) => {
            return Err(ValidatorError::incomplete(
                "incomplete port in JoinHostPort",
            ));
        }
        k => {
            return Err(ValidatorError::new(
                BottomKind::EvalError,
                format!("invalid port kind {k:?}"),
            ));
        }
    };

    let joined = if host_str.contains(':') {
        format!("[{host_str}]:{port_str}")
    } else {
        format!("{host_str}:{port_str}")
    };
    Ok(MaterializedValue::string(joined))
}

#[inline]
fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
}

fn path_escape(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "net.PathEscape")?;
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if is_unreserved(b) || matches!(b, b'$' | b'&' | b'+' | b',' | b':' | b'=' | b'@' | b';') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    Ok(MaterializedValue::string(out))
}

fn query_escape(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "net.QueryEscape")?;
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b == b' ' {
            out.push('+');
        } else if is_unreserved(b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    Ok(MaterializedValue::string(out))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlusAsSpace {
    Yes,
    No,
}

fn percent_unescape(s: &str, plus_as_space: PlusAsSpace) -> Result<String, ValidatorError> {
    let plus_as_space = matches!(plus_as_space, PlusAsSpace::Yes);
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                let h1 = bytes.get(i + 1).copied().ok_or_else(|| {
                    ValidatorError::new(
                        BottomKind::EvalError,
                        format!("invalid URL escape in {s:?}"),
                    )
                })?;
                let h2 = bytes.get(i + 2).copied().ok_or_else(|| {
                    ValidatorError::new(
                        BottomKind::EvalError,
                        format!("invalid URL escape in {s:?}"),
                    )
                })?;
                let d1 = (h1 as char).to_digit(16).ok_or_else(|| {
                    ValidatorError::new(
                        BottomKind::EvalError,
                        format!("invalid URL escape in {s:?}"),
                    )
                })?;
                let d2 = (h2 as char).to_digit(16).ok_or_else(|| {
                    ValidatorError::new(
                        BottomKind::EvalError,
                        format!("invalid URL escape in {s:?}"),
                    )
                })?;
                out.push(u8::try_from((d1 << 4) | d2).unwrap_or(u8::MAX));
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn path_unescape(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "net.PathUnescape")?;
    percent_unescape(s, PlusAsSpace::No).map(MaterializedValue::string)
}

fn query_unescape(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "net.QueryUnescape")?;
    percent_unescape(s, PlusAsSpace::Yes).map(MaterializedValue::string)
}
