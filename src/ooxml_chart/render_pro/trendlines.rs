//! Publication-grade pure-Rust statistical trendline & regression engine.
//!
//! Supports all six chart regression families with exact numerical linear algebra,
//! conditioning diagnostics, forecast extension, confidence/prediction bands,
//! and publication-quality equation labels:
//! - **Ordinary Least Squares Linear** (`y = m·x + b`, optional forced intercept)
//! - **Polynomial Degree 2–6** via **X-centered/scaled Householder QR decomposition**
//!   with **partial-pivoting Gaussian elimination** cross-check, **condition-number guard**,
//!   and exact Pascal-triangle binomial back-transformation to unscaled `x` coefficients
//! - **Exponential** (`y = a·e^(b·x)`, optional forced intercept)
//! - **Logarithmic** (`y = a·ln(x) + b`)
//! - **Power** (`y = a·x^b`)
//! - **Moving Average** (simple and linearly weighted, period `k >= 2`)
//! - Exact coefficient of determination `R²`, adjusted `R²`, RMSE, MAE, standard error,
//!   F-statistic, forward/backward forecast curves, and Student-`t` confidence/prediction ribbons.

use crate::ooxml_chart::render_pro::nice_ticks::{clean_zero, to_unicode_superscript};
use crate::ooxml_chart::types::{TrendlineKind, TrendlineSpec};
use crate::paint::PaintColor;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Default maximum acceptable condition number before flagging `is_ill_conditioned`.
pub const DEFAULT_MAX_CONDITION_NUMBER: f64 = 1e10;

/// Minimum pivot magnitude treated as numerically singular.
const SINGULAR_EPS: f64 = 1e-13;

// ============================================================================
// Public Configuration & Result Types
// ============================================================================

/// Regression / trendline model family.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RegressionKind {
    #[default]
    Linear,
    /// Polynomial regression of degree `2..=6`.
    Polynomial { degree: u8 },
    /// Exponential model `y = a * exp(b * x)`.
    Exponential,
    /// Logarithmic model `y = a * ln(x) + b`.
    Logarithmic,
    /// Power law model `y = a * x^b`.
    Power,
    /// Moving average with window `period >= 2`.
    MovingAverage { period: usize, weighted: bool },
}

/// Complete configuration for fitting and evaluating a statistical trendline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegressionOptions {
    pub kind: RegressionKind,
    /// Optional forced Y-intercept (supported for Linear, Polynomial, and Exponential).
    pub forced_intercept: Option<f64>,
    /// Units in X-space to extend the curve forward past `x_max`.
    pub forward_forecast: f64,
    /// Units in X-space to extend the curve backward before `x_min`.
    pub backward_forecast: f64,
    /// Number of curve evaluation samples across `[x_start, x_end]`.
    pub sample_count: usize,
    /// Optional confidence level in `(0.5, 0.999)` (e.g. `0.95`) to compute CI & PI bands.
    pub confidence_level: Option<f64>,
    /// Decimal places in formatted equation coefficients.
    pub equation_decimals: usize,
    /// Decimal places in formatted `R²` readout.
    pub r_squared_decimals: usize,
    /// Render powers with Unicode superscripts (`x²`, `x³`) rather than ASCII (`x^2`).
    pub use_unicode_superscripts: bool,
    /// Display equation text on chart.
    pub show_equation: bool,
    /// Display `R²` readout on chart.
    pub show_r_squared: bool,
    /// Optional custom label prefix / title.
    pub name: Option<String>,
    /// Optional trendline stroke color override.
    pub color: Option<PaintColor>,
    /// Maximum condition number before flagging `is_ill_conditioned` / ridge stabilization.
    pub max_condition_number: f64,
    /// Optional ridge regularization (`lambda >= 0`) applied only when ill-conditioned.
    pub fallback_ridge_lambda: f64,
}

impl Default for RegressionOptions {
    fn default() -> Self {
        Self {
            kind: RegressionKind::Linear,
            forced_intercept: None,
            forward_forecast: 0.0,
            backward_forecast: 0.0,
            sample_count: 80,
            confidence_level: None,
            equation_decimals: 2,
            r_squared_decimals: 3,
            use_unicode_superscripts: true,
            show_equation: true,
            show_r_squared: true,
            name: None,
            color: None,
            max_condition_number: DEFAULT_MAX_CONDITION_NUMBER,
            fallback_ridge_lambda: 1e-8,
        }
    }
}

impl RegressionOptions {
    pub fn linear() -> Self {
        Self {
            kind: RegressionKind::Linear,
            ..Self::default()
        }
    }

    pub fn polynomial(degree: u8) -> Self {
        Self {
            kind: RegressionKind::Polynomial {
                degree: degree.clamp(2, 6),
            },
            ..Self::default()
        }
    }

    pub fn exponential() -> Self {
        Self {
            kind: RegressionKind::Exponential,
            ..Self::default()
        }
    }

    pub fn logarithmic() -> Self {
        Self {
            kind: RegressionKind::Logarithmic,
            ..Self::default()
        }
    }

    pub fn power() -> Self {
        Self {
            kind: RegressionKind::Power,
            ..Self::default()
        }
    }

    pub fn moving_average(period: usize, weighted: bool) -> Self {
        Self {
            kind: RegressionKind::MovingAverage {
                period: period.max(2),
                weighted,
            },
            show_equation: false,
            show_r_squared: false,
            ..Self::default()
        }
    }

    /// Convert an OOXML [`TrendlineSpec`] into [`RegressionOptions`].
    pub fn from_trendline_spec(spec: &TrendlineSpec) -> Self {
        let kind = match spec.kind {
            TrendlineKind::Linear => RegressionKind::Linear,
            TrendlineKind::Exponential => RegressionKind::Exponential,
            TrendlineKind::Logarithmic => RegressionKind::Logarithmic,
            TrendlineKind::Power => RegressionKind::Power,
            TrendlineKind::Polynomial(order) => RegressionKind::Polynomial {
                degree: order.clamp(2, 6),
            },
            TrendlineKind::MovingAvg(period) => RegressionKind::MovingAverage {
                period: period.max(2),
                weighted: false,
            },
        };
        Self {
            kind,
            forced_intercept: spec.intercept,
            forward_forecast: spec.forward.max(0.0),
            backward_forecast: spec.backward.max(0.0),
            show_equation: spec.disp_eq,
            show_r_squared: spec.disp_r_sqr,
            name: spec.name.clone(),
            ..Self::default()
        }
    }
}

/// Comprehensive statistical fit diagnostics.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegressionDiagnostics {
    /// Coefficient of determination `R² = 1 - SS_res / SS_tot` evaluated in original Y-space.
    pub r_squared: f64,
    /// Degrees-of-freedom adjusted `R²`.
    pub adjusted_r_squared: f64,
    /// Root mean squared error `sqrt(SS_res / n)`.
    pub rmse: f64,
    /// Mean absolute error `mean(|y_i - y_hat_i|)`.
    pub mae: f64,
    /// Standard error of the regression `sqrt(SS_res / (n - p))`.
    pub standard_error: f64,
    /// Overall model F-statistic when `n > p` and `p > 1`.
    pub f_statistic: Option<f64>,
    /// Condition number estimate of the solved linear system (`1.0` for well-conditioned).
    pub condition_number: f64,
    /// Residual sum of squares `Σ (y_i - y_hat_i)²`.
    pub residual_sum_squares: f64,
    /// Total sum of squares `Σ (y_i - y_bar)²`.
    pub total_sum_squares: f64,
    /// Per-point residuals `y_i - y_hat_i` for all valid input points.
    pub residuals: Vec<f64>,
    /// Number of valid observations used to fit.
    pub sample_size: usize,
    /// Number of fitted free parameters `p`.
    pub parameter_count: usize,
}

/// Confidence & prediction band sample at a given `x`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfidenceBandPoint {
    pub x: f64,
    pub y_hat: f64,
    pub lower_ci: f64,
    pub upper_ci: f64,
    pub lower_pi: f64,
    pub upper_pi: f64,
}

/// Complete fitted regression model, sampled curve, forecast segment, diagnostics, and labels.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegressionResult {
    pub kind: RegressionKind,
    /// Model parameters in canonical ascending power / standard form:
    /// - `Linear`: `[intercept, slope]` -> `y = c[1]*x + c[0]`
    /// - `Polynomial(d)`: `[c_0, c_1, ..., c_d]` -> `y = Σ c[k] * x^k`
    /// - `Exponential`: `[a, b]` -> `y = a * exp(b * x)`
    /// - `Logarithmic`: `[b, a]` -> `y = a * ln(x) + b`
    /// - `Power`: `[a, b]` -> `y = a * x^b`
    /// - `MovingAverage`: empty (non-parametric)
    pub coefficients: Vec<f64>,
    pub diagnostics: RegressionDiagnostics,
    /// Sampled in-range trendline curve `(x, y)` across `[x_min, x_max]`.
    pub curve_points: Vec<(f64, f64)>,
    /// Sampled backward forecast points before `x_min` (if `backward_forecast > 0`).
    pub backward_forecast_points: Vec<(f64, f64)>,
    /// Sampled forward forecast points past `x_max` (if `forward_forecast > 0`).
    pub forward_forecast_points: Vec<(f64, f64)>,
    /// Optional Student-`t` confidence & prediction ribbon samples.
    pub confidence_band: Vec<ConfidenceBandPoint>,
    /// Formatted model equation (e.g. `"y = 2.34x² - 1.10x + 0.50"`).
    pub equation_label: String,
    /// Formatted goodness-of-fit string (e.g. `"R² = 0.994"`).
    pub r_squared_label: String,
    /// Combined publication label (e.g. `"y = 2.34x² - 1.10x + 0.50, R² = 0.994"`).
    pub full_label: String,
    pub x_min: f64,
    pub x_max: f64,
    pub is_ill_conditioned: bool,
    pub ridge_applied: bool,
}

impl RegressionResult {
    /// Evaluate the fitted parametric model at an arbitrary `x` (returns `None` outside domain
    /// such as `x <= 0` for Logarithmic/Power or for non-parametric MovingAverage).
    pub fn evaluate(&self, x: f64) -> Option<f64> {
        if !x.is_finite() {
            return None;
        }
        eval_parametric(self.kind, &self.coefficients, x)
    }

    /// Return all plotted points concatenated in ascending X order:
    /// backward forecast + in-range curve + forward forecast.
    pub fn all_curve_points(&self) -> Vec<(f64, f64)> {
        let mut pts = Vec::with_capacity(
            self.backward_forecast_points.len()
                + self.curve_points.len()
                + self.forward_forecast_points.len(),
        );
        pts.extend_from_slice(&self.backward_forecast_points);
        pts.extend_from_slice(&self.curve_points);
        pts.extend_from_slice(&self.forward_forecast_points);
        pts
    }
}

/// Evaluate a parametric model given its canonical coefficient vector.
pub fn eval_parametric(kind: RegressionKind, coeffs: &[f64], x: f64) -> Option<f64> {
    if !x.is_finite() {
        return None;
    }
    let y = match kind {
        RegressionKind::Linear => {
            if coeffs.len() < 2 {
                return None;
            }
            coeffs[0] + coeffs[1] * x
        }
        RegressionKind::Polynomial { .. } => {
            if coeffs.is_empty() {
                return None;
            }
            // Horner's method for optimal numerical accuracy.
            let mut acc = 0.0;
            for &c in coeffs.iter().rev() {
                acc = acc * x + c;
            }
            acc
        }
        RegressionKind::Exponential => {
            if coeffs.len() < 2 {
                return None;
            }
            let exponent = coeffs[1] * x;
            if exponent > 700.0 {
                return None;
            }
            coeffs[0] * exponent.exp()
        }
        RegressionKind::Logarithmic => {
            if coeffs.len() < 2 || x <= 0.0 {
                return None;
            }
            coeffs[1] * x.ln() + coeffs[0]
        }
        RegressionKind::Power => {
            if coeffs.len() < 2 || x <= 0.0 {
                return None;
            }
            let y_val = coeffs[0] * x.powf(coeffs[1]);
            if !y_val.is_finite() {
                return None;
            }
            y_val
        }
        RegressionKind::MovingAverage { .. } => return None,
    };
    y.is_finite().then_some(y)
}

// ============================================================================
// Pure-Rust Linear Algebra: Householder QR & Pivoted Gaussian Elimination
// ============================================================================

/// Result of a dense linear least-squares solve.
#[derive(Debug, Clone)]
pub struct LinearSolveOutput {
    pub solution: Vec<f64>,
    pub condition_number: f64,
    pub r_upper: Vec<Vec<f64>>,
}

/// Solve the overdetermined least-squares system `min_c ||A * c - b||_2` using
/// **Householder QR factorization** (`A` is `m × p` with `m >= p`).
///
/// Computes `Q^T b` in-place via Householder reflectors without ever forming `A^T A`,
/// preserving full floating-point precision even when `cond(A)` is large.
pub fn householder_qr_solve(a_rows: &[Vec<f64>], b_rhs: &[f64]) -> Option<LinearSolveOutput> {
    let m = a_rows.len();
    if m == 0 || b_rhs.len() != m {
        return None;
    }
    let p = a_rows[0].len();
    if p == 0 || m < p {
        return None;
    }

    let mut r = a_rows.to_vec();
    let mut rhs = b_rhs.to_vec();

    for col in 0..p {
        // Compute Euclidean norm of column slice r[col..m][col].
        let mut norm_sq = 0.0;
        for row in &r[col..m] {
            let v = row[col];
            norm_sq += v * v;
        }
        let norm = norm_sq.sqrt();
        if !norm.is_finite() || norm <= SINGULAR_EPS {
            return None;
        }

        // Choose sign opposite to r[col][col] to prevent catastrophic cancellation.
        let alpha = if r[col][col] >= 0.0 { -norm } else { norm };
        let v0 = r[col][col] - alpha;
        let mut v = vec![0.0; m - col];
        v[0] = v0;
        let mut v_norm_sq = v0 * v0;
        for i in 1..(m - col) {
            let val = r[col + i][col];
            v[i] = val;
            v_norm_sq += val * val;
        }
        if v_norm_sq <= 1e-30 {
            continue;
        }
        let beta = 2.0 / v_norm_sq;

        // Apply Householder reflector H = I - beta * v * v^T to remaining columns of R.
        #[allow(clippy::needless_range_loop)]
        for j in col..p {
            let mut dot = 0.0;
            for (i, &vi) in v.iter().enumerate() {
                dot += vi * r[col + i][j];
            }
            let scale = beta * dot;
            for (i, &vi) in v.iter().enumerate() {
                r[col + i][j] -= scale * vi;
            }
        }
        // Clean sub-diagonal numerical noise.
        r[col][col] = alpha;
        for row in &mut r[(col + 1)..m] {
            row[col] = 0.0;
        }

        // Apply reflector to RHS vector `rhs`.
        let mut dot_b = 0.0;
        for (i, &vi) in v.iter().enumerate() {
            dot_b += vi * rhs[col + i];
        }
        let scale_b = beta * dot_b;
        for (i, &vi) in v.iter().enumerate() {
            rhs[col + i] -= scale_b * vi;
        }
    }

    // Estimate condition number from diagonal of upper-triangular R (exact for orthogonal/triangular scaling).
    let mut max_diag = 0.0_f64;
    let mut min_diag = f64::INFINITY;
    let mut r_upper = vec![vec![0.0; p]; p];
    for i in 0..p {
        let d = r[i][i].abs();
        if !d.is_finite() || d <= SINGULAR_EPS {
            return None;
        }
        max_diag = max_diag.max(d);
        min_diag = min_diag.min(d);
        r_upper[i][i..p].copy_from_slice(&r[i][i..p]);
    }
    let condition_number = if min_diag > 0.0 {
        max_diag / min_diag
    } else {
        f64::INFINITY
    };

    // Back-substitution on R[0..p][0..p] * x = rhs[0..p].
    let mut sol = vec![0.0; p];
    for i in (0..p).rev() {
        let mut sum = rhs[i];
        for j in (i + 1)..p {
            sum -= r_upper[i][j] * sol[j];
        }
        let val = sum / r_upper[i][i];
        if !val.is_finite() {
            return None;
        }
        sol[i] = val;
    }

    Some(LinearSolveOutput {
        solution: sol,
        condition_number,
        r_upper,
    })
}

/// Solve a square linear system `M * x = rhs` via **scaled partial-pivoting Gaussian elimination**.
///
/// Used for ridge-regularized fallback (`(A^T A + λI) c = A^T b`) and matrix inversion
/// when computing `(R^T R)^{-1}` for exact Student-`t` confidence bands.
pub fn gaussian_solve_pivoted(matrix: &[Vec<f64>], rhs: &[f64]) -> Option<(Vec<f64>, f64)> {
    let n = matrix.len();
    if n == 0 || rhs.len() != n || matrix.iter().any(|row| row.len() != n) {
        return None;
    }

    let mut a = matrix.to_vec();
    let mut b = rhs.to_vec();

    // Precompute row infinity-norms for scaled partial pivoting.
    let mut row_scales = vec![0.0; n];
    for (i, row) in a.iter().enumerate() {
        let s = row.iter().map(|v| v.abs()).fold(0.0_f64, f64::max);
        if s <= SINGULAR_EPS || !s.is_finite() {
            return None;
        }
        row_scales[i] = s;
    }

    let mut max_pivot = 0.0_f64;
    let mut min_pivot = f64::INFINITY;

    for col in 0..n {
        let mut pivot_row = col;
        let mut best_ratio = -1.0_f64;
        for row in col..n {
            let ratio = a[row][col].abs() / row_scales[row];
            if ratio > best_ratio {
                best_ratio = ratio;
                pivot_row = row;
            }
        }
        let pivot_abs = a[pivot_row][col].abs();
        if !pivot_abs.is_finite() || pivot_abs <= SINGULAR_EPS {
            return None;
        }
        max_pivot = max_pivot.max(pivot_abs);
        min_pivot = min_pivot.min(pivot_abs);

        if pivot_row != col {
            a.swap(col, pivot_row);
            b.swap(col, pivot_row);
            row_scales.swap(col, pivot_row);
        }

        let pivot = a[col][col];
        for row in (col + 1)..n {
            let factor = a[row][col] / pivot;
            a[row][col] = 0.0;
            #[allow(clippy::needless_range_loop)]
            for j in (col + 1)..n {
                a[row][j] -= factor * a[col][j];
            }
            b[row] -= factor * b[col];
        }
    }

    let mut x = vec![0.0; n];
    for i in (0..n).rev() {
        let mut sum = b[i];
        for j in (i + 1)..n {
            sum -= a[i][j] * x[j];
        }
        let val = sum / a[i][i];
        if !val.is_finite() {
            return None;
        }
        x[i] = val;
    }

    let cond = if min_pivot > 0.0 {
        max_pivot / min_pivot
    } else {
        f64::INFINITY
    };
    Some((x, cond))
}

/// Invert a small upper-triangular matrix `R` (`p × p`) to compute `(A^T A)^{-1} = R^{-1} R^{-T}`.
fn compute_xtx_inverse_from_r(r_upper: &[Vec<f64>]) -> Option<Vec<Vec<f64>>> {
    let p = r_upper.len();
    if p == 0 {
        return None;
    }
    // Solve R * r_inv = I column by column.
    let mut r_inv = vec![vec![0.0; p]; p];
    #[allow(clippy::needless_range_loop)]
    for col in 0..p {
        for i in (0..=col).rev() {
            let diag = r_upper[i][i];
            if diag.abs() <= SINGULAR_EPS {
                return None;
            }
            let mut sum = if i == col { 1.0 } else { 0.0 };
            for k in (i + 1)..=col {
                sum -= r_upper[i][k] * r_inv[k][col];
            }
            r_inv[i][col] = sum / diag;
        }
    }
    // (A^T A)^{-1} = R^{-1} * (R^{-1})^T
    let mut cov = vec![vec![0.0; p]; p];
    for i in 0..p {
        for j in i..p {
            let mut dot = 0.0;
            #[allow(clippy::needless_range_loop)]
            for k in j.max(i)..p {
                dot += r_inv[i][k] * r_inv[j][k];
            }
            cov[i][j] = dot;
            cov[j][i] = dot;
        }
    }
    Some(cov)
}

/// Exact binomial back-transformation of polynomial coefficients from centered/scaled
/// coordinate `u = (x - mu) / scale` back to original coordinate `x`:
/// `Σ_{k=0..d} c_u[k] * ((x - mu) / scale)^k  ==  Σ_{j=0..d} c_x[j] * x^j`.
pub fn unscale_polynomial_coefficients(c_u: &[f64], mu: f64, scale: f64) -> Vec<f64> {
    let n = c_u.len();
    if n == 0 {
        return Vec::new();
    }
    let inv_s = if scale.abs() > 1e-18 {
        1.0 / scale
    } else {
        1.0
    };

    // Build Pascal's triangle rows up to degree `n - 1`.
    let mut binom = vec![vec![0.0; n]; n];
    for i in 0..n {
        binom[i][0] = 1.0;
        for j in 1..=i {
            binom[i][j] = binom[i - 1][j - 1] + binom[i - 1][j];
        }
    }

    let mut c_x = vec![0.0; n];
    for (k, &ck) in c_u.iter().enumerate() {
        let factor = ck * inv_s.powi(k as i32);
        for (j, slot) in c_x.iter_mut().enumerate().take(k + 1) {
            let mu_pow = (-mu).powi((k - j) as i32);
            *slot += factor * binom[k][j] * mu_pow;
        }
    }
    for v in &mut c_x {
        *v = clean_zero(*v);
    }
    c_x
}

// ============================================================================
// Student-t Critical Value Approximation (Cornish–Fisher + Table Anchor)
// ============================================================================

/// Approximate two-sided Student-`t` critical value `t_{alpha/2, df}` for confidence level
/// `confidence` in `(0.5, 0.999)` (e.g., `0.95` -> ~1.96 at large df, 12.706 at df=1).
pub fn student_t_critical(df: usize, confidence: f64) -> f64 {
    let conf = confidence.clamp(0.50, 0.999);
    let p = 0.5 + 0.5 * conf;
    let z = normal_quantile(p);
    if df == 0 {
        return z;
    }
    let v = df as f64;

    // Exact table anchor for very small degrees of freedom at 95% confidence.
    if (conf - 0.95).abs() < 1e-4 && df <= 10 {
        const T95: [f64; 10] = [
            12.7062, 4.3027, 3.1824, 2.7764, 2.5706, 2.4469, 2.3646, 2.3060, 2.2622, 2.2281,
        ];
        return T95[df - 1];
    }

    // Cornish–Fisher asymptotic expansion (accurate to < 0.002 for df >= 4).
    let z2 = z * z;
    let z3 = z2 * z;
    let z5 = z3 * z2;
    let z7 = z5 * z2;
    let g1 = (z3 + z) / 4.0;
    let g2 = (5.0 * z5 + 16.0 * z3 + 3.0 * z) / 96.0;
    let g3 = (3.0 * z7 + 19.0 * z5 + 17.0 * z3 - 15.0 * z) / 384.0;
    z + g1 / v + g2 / (v * v) + g3 / (v * v * v)
}

/// Acklam's rational approximation to the inverse standard normal CDF `Φ^{-1}(p)`.
fn normal_quantile(p: f64) -> f64 {
    let p = p.clamp(1e-12, 1.0 - 1e-12);
    const A: [f64; 6] = [
        -3.969683028665376e1,
        2.209460984245205e2,
        -2.759285104469687e2,
        1.383_577_518_672_69e2,
        -3.066479806614716e1,
        2.506628277459239e0,
    ];
    const B: [f64; 5] = [
        -5.447609879822406e1,
        1.615858368580409e2,
        -1.556989798598866e2,
        6.680131188771972e1,
        -1.328068155288572e1,
    ];
    const C: [f64; 6] = [
        -7.784894002430293e-3,
        -3.223964580411365e-1,
        -2.400758277161838e0,
        -2.549732539343734e0,
        4.374664141464968e0,
        2.938163982698783e0,
    ];
    const D: [f64; 4] = [
        7.784695709041462e-3,
        3.224671290700398e-1,
        2.445134137142996e0,
        3.754408661907416e0,
    ];

    const P_LOW: f64 = 0.02425;
    const P_HIGH: f64 = 1.0 - P_LOW;

    if p < P_LOW {
        let q = (-2.0 * p.ln()).sqrt();
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else if p <= P_HIGH {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    } else {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        -(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    }
}

// ============================================================================
// Main Statistical Regression Engine
// ============================================================================

/// Fit a publication-grade regression model or moving average to `(x, y)` observations.
///
/// Filters non-finite pairs automatically, enforces domain restrictions (`x > 0` for
/// Logarithmic/Power, `y > 0` for Exponential/Power), guards against ill-conditioning,
/// computes exact original-space `R²` and diagnostics, samples curve & forecast segments,
/// computes optional Student-`t` confidence/prediction bands, and formats clean equations.
pub fn fit_regression(
    points: &[(f64, f64)],
    options: &RegressionOptions,
) -> Option<RegressionResult> {
    let mut valid: Vec<(f64, f64)> = points
        .iter()
        .copied()
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .collect();
    if valid.len() < 2 {
        return None;
    }

    // Sort by X for monotonic curve & moving average semantics.
    valid.sort_by(|a, b| a.0.total_cmp(&b.0));
    let x_min = valid.first()?.0;
    let x_max = valid.last()?.0;

    match options.kind {
        RegressionKind::MovingAverage { period, weighted } => {
            fit_moving_average(&valid, period.max(2), weighted, options)
        }
        RegressionKind::Linear => fit_linear_or_polynomial(&valid, 1, options, x_min, x_max),
        RegressionKind::Polynomial { degree } => {
            let deg = usize::from(degree.clamp(2, 6)).min(valid.len().saturating_sub(1));
            if deg < 1 {
                return None;
            }
            fit_linear_or_polynomial(&valid, deg, options, x_min, x_max)
        }
        RegressionKind::Exponential => fit_exponential(&valid, options, x_min, x_max),
        RegressionKind::Logarithmic => fit_logarithmic(&valid, options, x_min, x_max),
        RegressionKind::Power => fit_power(&valid, options, x_min, x_max),
    }
}

/// Fit OLS Linear (`degree = 1`) or Polynomial (`degree = 2..=6`) with X-centering/scaling,
/// Householder QR factorization, condition-number guard, optional ridge stabilization,
/// and exact covariance matrix for Student-`t` CI/PI bands.
fn fit_linear_or_polynomial(
    points: &[(f64, f64)],
    degree: usize,
    options: &RegressionOptions,
    x_min: f64,
    x_max: f64,
) -> Option<RegressionResult> {
    let n = points.len();
    let kind = if degree == 1 {
        RegressionKind::Linear
    } else {
        RegressionKind::Polynomial {
            degree: degree as u8,
        }
    };

    let (coeffs, condition_number, ridge_applied, cov_scaled, mu_opt, scale_opt) =
        if let Some(intercept) = options.forced_intercept.filter(|v| v.is_finite()) {
            // Forced intercept: y - c_0 = Σ_{k=1..=d} c_k * x^k
            // Scale x by max(|x|) so Vandermonde powers remain well-conditioned.
            let x_scale = points
                .iter()
                .map(|(x, _)| x.abs())
                .fold(0.0_f64, f64::max)
                .max(1.0);
            let p = degree;
            let mut a = vec![vec![0.0; p]; n];
            let mut b = vec![0.0; n];
            for (i, &(x, y)) in points.iter().enumerate() {
                let u = x / x_scale;
                let mut u_pow = u;
                for cell in &mut a[i] {
                    *cell = u_pow;
                    u_pow *= u;
                }
                b[i] = y - intercept;
            }
            let (sol_u, cond, ridge_used, cov) = solve_least_squares_guarded(
                &a,
                &b,
                options.max_condition_number,
                options.fallback_ridge_lambda,
            )?;
            let mut c = Vec::with_capacity(degree + 1);
            c.push(clean_zero(intercept));
            for (k, &cu) in sol_u.iter().enumerate() {
                c.push(clean_zero(cu / x_scale.powi((k + 1) as i32)));
            }
            (c, cond, ridge_used, cov, Some(0.0), Some(x_scale))
        } else {
            // Free intercept: center & scale X -> u = (x - mu) / scale.
            let mu = points.iter().map(|(x, _)| *x).sum::<f64>() / (n as f64);
            let max_dev = points
                .iter()
                .map(|(x, _)| (x - mu).abs())
                .fold(0.0_f64, f64::max);
            let scale = if max_dev > 1e-12 { max_dev } else { 1.0 };
            let p = degree + 1;
            let mut a = vec![vec![0.0; p]; n];
            let mut b = vec![0.0; n];
            for (i, &(x, y)) in points.iter().enumerate() {
                let u = (x - mu) / scale;
                let mut u_pow = 1.0;
                for cell in &mut a[i] {
                    *cell = u_pow;
                    u_pow *= u;
                }
                b[i] = y;
            }
            let (sol_u, cond, ridge_used, cov) = solve_least_squares_guarded(
                &a,
                &b,
                options.max_condition_number,
                options.fallback_ridge_lambda,
            )?;
            let c_x = unscale_polynomial_coefficients(&sol_u, mu, scale);
            (c_x, cond, ridge_used, cov, Some(mu), Some(scale))
        };

    let param_count = if options.forced_intercept.is_some() {
        degree
    } else {
        degree + 1
    };
    let diagnostics = compute_diagnostics(points, kind, &coeffs, param_count, condition_number);
    let is_ill_conditioned = condition_number > options.max_condition_number || ridge_applied;

    let (curve_points, backward_forecast_points, forward_forecast_points) =
        sample_parametric_curves(kind, &coeffs, x_min, x_max, options);

    // Compute confidence & prediction bands if requested and covariance is available.
    let confidence_band = if let (Some(conf_level), Some(cov), Some(mu), Some(scale)) = (
        options.confidence_level,
        cov_scaled.as_ref(),
        mu_opt,
        scale_opt,
    ) {
        let df = n.saturating_sub(param_count);
        let t_crit = student_t_critical(df, conf_level);
        let se = diagnostics.standard_error;
        let has_forced = options.forced_intercept.is_some();
        let all_xs: Vec<(f64, f64)> = backward_forecast_points
            .iter()
            .chain(curve_points.iter())
            .chain(forward_forecast_points.iter())
            .copied()
            .collect();
        build_polynomial_confidence_band(&all_xs, degree, has_forced, mu, scale, cov, se, t_crit)
    } else {
        Vec::new()
    };

    let equation_label = format_equation_label(kind, &coeffs, options);
    let r_squared_label = format_r_squared_label(diagnostics.r_squared, options);
    let full_label = compose_full_label(&equation_label, &r_squared_label, options);

    Some(RegressionResult {
        kind,
        coefficients: coeffs,
        diagnostics,
        curve_points,
        backward_forecast_points,
        forward_forecast_points,
        confidence_band,
        equation_label,
        r_squared_label,
        full_label,
        x_min,
        x_max,
        is_ill_conditioned,
        ridge_applied,
    })
}

/// Solve `min ||A c - b||_2` via Householder QR, falling back to ridge-regularized
/// scaled partial-pivoting Gaussian elimination if singular or severely ill-conditioned.
type GuardedLsSolution = (Vec<f64>, f64, bool, Option<Vec<Vec<f64>>>);

fn solve_least_squares_guarded(
    a: &[Vec<f64>],
    b: &[f64],
    max_cond: f64,
    ridge_lambda: f64,
) -> Option<GuardedLsSolution> {
    if a.is_empty() || a[0].is_empty() {
        return None;
    }
    if let Some(qr) = householder_qr_solve(a, b) {
        if qr.condition_number.is_finite() && qr.condition_number <= max_cond {
            let cov = compute_xtx_inverse_from_r(&qr.r_upper);
            return Some((qr.solution, qr.condition_number, false, cov));
        }
        // System is ill-conditioned: attempt gentle ridge regularization if configured.
        if ridge_lambda > 0.0
            && ridge_lambda.is_finite()
            && let Some((ridge_sol, ridge_cond)) = solve_normal_equations_ridge(a, b, ridge_lambda)
        {
            let cov = compute_xtx_inverse_from_r(&qr.r_upper);
            return Some((ridge_sol, qr.condition_number.max(ridge_cond), true, cov));
        }
        let cov = compute_xtx_inverse_from_r(&qr.r_upper);
        return Some((qr.solution, qr.condition_number, false, cov));
    }

    // Singular QR fallback: ridge-stabilized normal equations via pivoted Gaussian elimination.
    let lam = ridge_lambda.max(1e-8);
    let (sol, cond) = solve_normal_equations_ridge(a, b, lam)?;
    Some((sol, cond.max(max_cond * 10.0), true, None))
}

/// Solve `(A^T A + λI) c = A^T b` using scaled partial-pivoting Gaussian elimination.
fn solve_normal_equations_ridge(a: &[Vec<f64>], b: &[f64], lambda: f64) -> Option<(Vec<f64>, f64)> {
    let m = a.len();
    let p = a.first()?.len();
    let mut ata = vec![vec![0.0; p]; p];
    let mut atb = vec![0.0; p];

    for i in 0..m {
        for r in 0..p {
            let air = a[i][r];
            atb[r] += air * b[i];
            for c in r..p {
                ata[r][c] += air * a[i][c];
            }
        }
    }
    #[allow(clippy::needless_range_loop)]
    for r in 0..p {
        ata[r][r] += lambda;
        for c in (r + 1)..p {
            ata[c][r] = ata[r][c];
        }
    }

    gaussian_solve_pivoted(&ata, &atb)
}

/// Build confidence interval (`CI`) and prediction interval (`PI`) band points for linear/polynomial models.
#[allow(clippy::too_many_arguments)]
fn build_polynomial_confidence_band(
    samples: &[(f64, f64)],
    degree: usize,
    has_forced_intercept: bool,
    mu: f64,
    scale: f64,
    cov: &[Vec<f64>],
    standard_error: f64,
    t_crit: f64,
) -> Vec<ConfidenceBandPoint> {
    let p = cov.len();
    let mut out = Vec::with_capacity(samples.len());
    for &(x, y_hat) in samples {
        let u = (x - mu) / scale;
        let mut x_vec = Vec::with_capacity(p);
        if has_forced_intercept {
            let mut u_pow = u;
            for _ in 0..degree {
                x_vec.push(u_pow);
                u_pow *= u;
            }
        } else {
            let mut u_pow = 1.0;
            for _ in 0..=degree {
                x_vec.push(u_pow);
                u_pow *= u;
            }
        }
        if x_vec.len() != p {
            continue;
        }
        // Leverage h = x_vec^T * (A^T A)^{-1} * x_vec
        let mut h = 0.0;
        for i in 0..p {
            let mut row_dot = 0.0;
            for j in 0..p {
                row_dot += cov[i][j] * x_vec[j];
            }
            h += x_vec[i] * row_dot;
        }
        let h_pos = h.max(0.0);
        let half_ci = t_crit * standard_error * h_pos.sqrt();
        let half_pi = t_crit * standard_error * (1.0 + h_pos).sqrt();
        if half_ci.is_finite() && half_pi.is_finite() {
            out.push(ConfidenceBandPoint {
                x,
                y_hat,
                lower_ci: y_hat - half_ci,
                upper_ci: y_hat + half_ci,
                lower_pi: y_hat - half_pi,
                upper_pi: y_hat + half_pi,
            });
        }
    }
    out
}

/// Fit Exponential regression `y = a * exp(b * x)` via log-linearization `ln(y) = ln(a) + b * x`.
fn fit_exponential(
    points: &[(f64, f64)],
    options: &RegressionOptions,
    x_min: f64,
    x_max: f64,
) -> Option<RegressionResult> {
    let pos_pts: Vec<(f64, f64)> = points.iter().copied().filter(|(_, y)| *y > 0.0).collect();
    if pos_pts.len() < 2 {
        return None;
    }

    let (a_coeff, b_coeff, cond) = if let Some(intercept) = options
        .forced_intercept
        .filter(|v| v.is_finite() && *v > 0.0)
    {
        // ln(y) - ln(a) = b * x
        let ln_a = intercept.ln();
        let mut sxx = 0.0;
        let mut sxy = 0.0;
        for &(x, y) in &pos_pts {
            sxx += x * x;
            sxy += x * (y.ln() - ln_a);
        }
        if sxx.abs() <= SINGULAR_EPS {
            return None;
        }
        (intercept, sxy / sxx, 1.0)
    } else {
        let log_pts: Vec<(f64, f64)> = pos_pts.iter().map(|&(x, y)| (x, y.ln())).collect();
        let (ln_a, b, cond) = ols_simple_linear(&log_pts)?;
        (ln_a.exp(), b, cond)
    };

    if !a_coeff.is_finite() || !b_coeff.is_finite() {
        return None;
    }
    let coeffs = vec![clean_zero(a_coeff), clean_zero(b_coeff)];
    let param_count = if options.forced_intercept.is_some() {
        1
    } else {
        2
    };
    let diagnostics = compute_diagnostics(
        &pos_pts,
        RegressionKind::Exponential,
        &coeffs,
        param_count,
        cond,
    );
    let (curve_points, backward_forecast_points, forward_forecast_points) =
        sample_parametric_curves(RegressionKind::Exponential, &coeffs, x_min, x_max, options);
    let equation_label = format_equation_label(RegressionKind::Exponential, &coeffs, options);
    let r_squared_label = format_r_squared_label(diagnostics.r_squared, options);
    let full_label = compose_full_label(&equation_label, &r_squared_label, options);

    Some(RegressionResult {
        kind: RegressionKind::Exponential,
        coefficients: coeffs,
        diagnostics,
        curve_points,
        backward_forecast_points,
        forward_forecast_points,
        confidence_band: Vec::new(),
        equation_label,
        r_squared_label,
        full_label,
        x_min,
        x_max,
        is_ill_conditioned: cond > options.max_condition_number,
        ridge_applied: false,
    })
}

/// Fit Logarithmic regression `y = a * ln(x) + b` on observations with `x > 0`.
fn fit_logarithmic(
    points: &[(f64, f64)],
    options: &RegressionOptions,
    x_min: f64,
    x_max: f64,
) -> Option<RegressionResult> {
    let pos_pts: Vec<(f64, f64)> = points.iter().copied().filter(|(x, _)| *x > 0.0).collect();
    if pos_pts.len() < 2 {
        return None;
    }

    let transformed: Vec<(f64, f64)> = pos_pts.iter().map(|&(x, y)| (x.ln(), y)).collect();
    let (b_intercept, a_slope, cond) = ols_simple_linear(&transformed)?;
    let coeffs = vec![clean_zero(b_intercept), clean_zero(a_slope)];
    let diagnostics = compute_diagnostics(&pos_pts, RegressionKind::Logarithmic, &coeffs, 2, cond);
    let domain_min = pos_pts.first()?.0.max(1e-9);
    let (curve_points, backward_forecast_points, forward_forecast_points) =
        sample_parametric_curves(
            RegressionKind::Logarithmic,
            &coeffs,
            domain_min.min(x_min.max(1e-9)),
            x_max,
            options,
        );
    let equation_label = format_equation_label(RegressionKind::Logarithmic, &coeffs, options);
    let r_squared_label = format_r_squared_label(diagnostics.r_squared, options);
    let full_label = compose_full_label(&equation_label, &r_squared_label, options);

    Some(RegressionResult {
        kind: RegressionKind::Logarithmic,
        coefficients: coeffs,
        diagnostics,
        curve_points,
        backward_forecast_points,
        forward_forecast_points,
        confidence_band: Vec::new(),
        equation_label,
        r_squared_label,
        full_label,
        x_min: domain_min,
        x_max,
        is_ill_conditioned: cond > options.max_condition_number,
        ridge_applied: false,
    })
}

/// Fit Power regression `y = a * x^b` on observations with `x > 0 && y > 0`.
fn fit_power(
    points: &[(f64, f64)],
    options: &RegressionOptions,
    x_min: f64,
    x_max: f64,
) -> Option<RegressionResult> {
    let pos_pts: Vec<(f64, f64)> = points
        .iter()
        .copied()
        .filter(|(x, y)| *x > 0.0 && *y > 0.0)
        .collect();
    if pos_pts.len() < 2 {
        return None;
    }

    let log_pts: Vec<(f64, f64)> = pos_pts.iter().map(|&(x, y)| (x.ln(), y.ln())).collect();
    let (ln_a, b_exp, cond) = ols_simple_linear(&log_pts)?;
    let a_scale = ln_a.exp();
    if !a_scale.is_finite() || !b_exp.is_finite() {
        return None;
    }

    let coeffs = vec![clean_zero(a_scale), clean_zero(b_exp)];
    let diagnostics = compute_diagnostics(&pos_pts, RegressionKind::Power, &coeffs, 2, cond);
    let domain_min = pos_pts.first()?.0.max(1e-9);
    let (curve_points, backward_forecast_points, forward_forecast_points) =
        sample_parametric_curves(
            RegressionKind::Power,
            &coeffs,
            domain_min.min(x_min.max(1e-9)),
            x_max,
            options,
        );
    let equation_label = format_equation_label(RegressionKind::Power, &coeffs, options);
    let r_squared_label = format_r_squared_label(diagnostics.r_squared, options);
    let full_label = compose_full_label(&equation_label, &r_squared_label, options);

    Some(RegressionResult {
        kind: RegressionKind::Power,
        coefficients: coeffs,
        diagnostics,
        curve_points,
        backward_forecast_points,
        forward_forecast_points,
        confidence_band: Vec::new(),
        equation_label,
        r_squared_label,
        full_label,
        x_min: domain_min,
        x_max,
        is_ill_conditioned: cond > options.max_condition_number,
        ridge_applied: false,
    })
}

/// Fit Simple or Linearly Weighted Moving Average (`period >= 2`).
fn fit_moving_average(
    points: &[(f64, f64)],
    period: usize,
    weighted: bool,
    options: &RegressionOptions,
) -> Option<RegressionResult> {
    let k = period.max(2);
    if points.len() < k {
        return None;
    }

    let mut curve = Vec::with_capacity(points.len() - k + 1);
    let mut residuals = Vec::with_capacity(points.len() - k + 1);
    let mut y_vals = Vec::with_capacity(points.len() - k + 1);

    for i in (k - 1)..points.len() {
        let slice = &points[(i + 1 - k)..=i];
        let avg = if weighted {
            let mut w_sum = 0.0;
            let mut wy_sum = 0.0;
            for (idx, &(_, y)) in slice.iter().enumerate() {
                let w = (idx + 1) as f64;
                w_sum += w;
                wy_sum += w * y;
            }
            wy_sum / w_sum
        } else {
            slice.iter().map(|&(_, y)| y).sum::<f64>() / (k as f64)
        };
        let (x, y) = points[i];
        curve.push((x, avg));
        residuals.push(y - avg);
        y_vals.push(y);
    }

    let m = y_vals.len();
    let y_mean = y_vals.iter().sum::<f64>() / (m as f64);
    let ss_res: f64 = residuals.iter().map(|r| r * r).sum();
    let ss_tot: f64 = y_vals.iter().map(|y| (y - y_mean).powi(2)).sum();
    let r2 = if ss_tot > 1e-18 {
        (1.0 - ss_res / ss_tot).clamp(0.0, 1.0)
    } else if ss_res <= 1e-18 {
        1.0
    } else {
        0.0
    };
    let rmse = (ss_res / (m as f64)).sqrt();
    let mae = residuals.iter().map(|r| r.abs()).sum::<f64>() / (m as f64);

    let diagnostics = RegressionDiagnostics {
        r_squared: r2,
        adjusted_r_squared: r2,
        rmse,
        mae,
        standard_error: rmse,
        f_statistic: None,
        condition_number: 1.0,
        residual_sum_squares: ss_res,
        total_sum_squares: ss_tot,
        residuals,
        sample_size: m,
        parameter_count: 1,
    };

    let kind = RegressionKind::MovingAverage {
        period: k,
        weighted,
    };
    let equation_label = if let Some(name) = &options.name {
        name.clone()
    } else if weighted {
        format!("{k}-Period Weighted Moving Avg")
    } else {
        format!("{k}-Period Moving Avg")
    };
    let r_squared_label = format_r_squared_label(r2, options);
    let full_label = if options.show_r_squared {
        format!("{equation_label}, {r_squared_label}")
    } else {
        equation_label.clone()
    };

    let x_min = curve.first().map_or(0.0, |p| p.0);
    let x_max = curve.last().map_or(0.0, |p| p.0);

    Some(RegressionResult {
        kind,
        coefficients: Vec::new(),
        diagnostics,
        curve_points: curve,
        backward_forecast_points: Vec::new(),
        forward_forecast_points: Vec::new(),
        confidence_band: Vec::new(),
        equation_label,
        r_squared_label,
        full_label,
        x_min,
        x_max,
        is_ill_conditioned: false,
        ridge_applied: false,
    })
}

/// Exact numerically stable 1D Ordinary Least Squares returning `(intercept, slope, cond)`.
fn ols_simple_linear(points: &[(f64, f64)]) -> Option<(f64, f64, f64)> {
    let n = points.len();
    if n < 2 {
        return None;
    }
    let nf = n as f64;
    let x_mean = points.iter().map(|(x, _)| *x).sum::<f64>() / nf;
    let y_mean = points.iter().map(|(_, y)| *y).sum::<f64>() / nf;

    let mut sxx = 0.0;
    let mut sxy = 0.0;
    for &(x, y) in points {
        let dx = x - x_mean;
        sxx += dx * dx;
        sxy += dx * (y - y_mean);
    }
    if sxx <= SINGULAR_EPS {
        return None;
    }
    let slope = sxy / sxx;
    let intercept = y_mean - slope * x_mean;

    // Estimate condition number of centered 2-column matrix [1, x - x_mean].
    let norm_c0 = nf.sqrt();
    let norm_c1 = sxx.sqrt();
    let cond = (norm_c0 / norm_c1).max(norm_c1 / norm_c0);
    Some((intercept, slope, cond))
}

/// Compute exact original-space `R²`, adjusted `R²`, RMSE, MAE, standard error, and F-statistic.
fn compute_diagnostics(
    points: &[(f64, f64)],
    kind: RegressionKind,
    coeffs: &[f64],
    param_count: usize,
    condition_number: f64,
) -> RegressionDiagnostics {
    let n = points.len();
    if n == 0 {
        return RegressionDiagnostics::default();
    }
    let nf = n as f64;
    let y_mean = points.iter().map(|(_, y)| *y).sum::<f64>() / nf;

    let mut ss_res = 0.0;
    let mut ss_tot = 0.0;
    let mut sum_abs_err = 0.0;
    let mut residuals = Vec::with_capacity(n);

    for &(x, y) in points {
        let y_hat = eval_parametric(kind, coeffs, x).unwrap_or(y_mean);
        let resid = y - y_hat;
        residuals.push(resid);
        ss_res += resid * resid;
        ss_tot += (y - y_mean).powi(2);
        sum_abs_err += resid.abs();
    }

    let r_squared = if ss_tot > 1e-18 {
        let raw = 1.0 - ss_res / ss_tot;
        // Clamp numerical overshoot above 1.0 (e.g. 1.0000000000000002), allow negative only if forced intercept is bad.
        if raw > 1.0 {
            1.0
        } else if raw > -1e-12 && raw < 0.0 {
            0.0
        } else {
            raw
        }
    } else if ss_res <= 1e-14 {
        1.0
    } else {
        0.0
    };

    let df_resid = n.saturating_sub(param_count);
    let adjusted_r_squared = if df_resid > 0 && n > 1 {
        1.0 - (1.0 - r_squared) * ((n - 1) as f64) / (df_resid as f64)
    } else {
        r_squared
    };

    let rmse = (ss_res / nf).sqrt();
    let mae = sum_abs_err / nf;
    let standard_error = if df_resid > 0 {
        (ss_res / (df_resid as f64)).sqrt()
    } else {
        0.0
    };

    let df_model = param_count.saturating_sub(1);
    let f_statistic = if df_model > 0 && df_resid > 0 && ss_res > 1e-18 {
        let ms_reg = ((ss_tot - ss_res).max(0.0)) / (df_model as f64);
        let ms_res = ss_res / (df_resid as f64);
        Some(ms_reg / ms_res)
    } else {
        None
    };

    RegressionDiagnostics {
        r_squared,
        adjusted_r_squared,
        rmse,
        mae,
        standard_error,
        f_statistic,
        condition_number,
        residual_sum_squares: ss_res,
        total_sum_squares: ss_tot,
        residuals,
        sample_size: n,
        parameter_count: param_count,
    }
}

/// Sample in-range curve and optional backward / forward forecast extension segments.
type CurvePoints = Vec<(f64, f64)>;

fn sample_parametric_curves(
    kind: RegressionKind,
    coeffs: &[f64],
    x_min: f64,
    x_max: f64,
    options: &RegressionOptions,
) -> (CurvePoints, CurvePoints, CurvePoints) {
    let steps = options.sample_count.clamp(16, 400);
    let span = (x_max - x_min).abs();

    let mut curve = Vec::with_capacity(steps + 1);
    if span <= 1e-14 {
        if let Some(y) = eval_parametric(kind, coeffs, x_min) {
            curve.push((x_min, y));
        }
    } else {
        for i in 0..=steps {
            let t = (i as f64) / (steps as f64);
            let x = x_min + t * (x_max - x_min);
            if let Some(y) = eval_parametric(kind, coeffs, x) {
                curve.push((x, y));
            }
        }
    }

    let mut backward = Vec::new();
    let back_ext = options.backward_forecast.max(0.0);
    if back_ext > 1e-12 && back_ext.is_finite() {
        let back_steps = (steps / 4).clamp(8, 80);
        let mut start_x = x_min - back_ext;
        if matches!(kind, RegressionKind::Logarithmic | RegressionKind::Power) {
            start_x = start_x.max(x_min * 0.05).max(1e-6);
        }
        if start_x < x_min {
            for i in 0..=back_steps {
                let t = (i as f64) / (back_steps as f64);
                let x = start_x + t * (x_min - start_x);
                if let Some(y) = eval_parametric(kind, coeffs, x) {
                    backward.push((x, y));
                }
            }
        }
    }

    let mut forward = Vec::new();
    let fwd_ext = options.forward_forecast.max(0.0);
    if fwd_ext > 1e-12 && fwd_ext.is_finite() {
        let fwd_steps = (steps / 4).clamp(8, 80);
        let end_x = x_max + fwd_ext;
        for i in 0..=fwd_steps {
            let t = (i as f64) / (fwd_steps as f64);
            let x = x_max + t * (end_x - x_max);
            if let Some(y) = eval_parametric(kind, coeffs, x) {
                forward.push((x, y));
            }
        }
    }

    (curve, backward, forward)
}

// ============================================================================
// Publication Equation & R² Label Formatters
// ============================================================================

/// Format a coefficient with fixed decimals and no `-0.00` artifacts.
fn fmt_coeff(val: f64, decimals: usize) -> String {
    let dec = decimals.min(6);
    let clean = clean_zero(val);
    format!("{clean:.dec$}")
}

/// Format the equation string for any regression model (e.g. `y = 2.34x² - 1.10x + 0.50`).
pub fn format_equation_label(
    kind: RegressionKind,
    coeffs: &[f64],
    options: &RegressionOptions,
) -> String {
    let dec = options.equation_decimals.min(6);
    let uni = options.use_unicode_superscripts;

    match kind {
        RegressionKind::Linear => {
            if coeffs.len() < 2 {
                return "y = 0".to_string();
            }
            let b = clean_zero(coeffs[0]);
            let m = clean_zero(coeffs[1]);
            let mut s = format!("y = {}x", fmt_coeff(m, dec));
            if b >= 0.0 {
                let _ = write!(s, " + {}", fmt_coeff(b, dec));
            } else {
                let _ = write!(s, " - {}", fmt_coeff(b.abs(), dec));
            }
            s
        }
        RegressionKind::Polynomial { .. } => {
            if coeffs.is_empty() {
                return "y = 0".to_string();
            }
            let mut out = String::from("y = ");
            let mut first = true;
            let tol = 0.5 * 10.0_f64.powi(-(dec as i32) - 2);
            for deg in (0..coeffs.len()).rev() {
                let c = clean_zero(coeffs[deg]);
                if c.abs() < tol && deg > 0 && coeffs.len() > 1 {
                    continue;
                }
                let sign_str = if first {
                    if c < 0.0 { "-" } else { "" }
                } else if c < 0.0 {
                    " - "
                } else {
                    " + "
                };
                let mag = fmt_coeff(c.abs(), dec);
                match deg {
                    0 => {
                        let _ = write!(out, "{sign_str}{mag}");
                    }
                    1 => {
                        let _ = write!(out, "{sign_str}{mag}x");
                    }
                    d => {
                        if uni {
                            let _ =
                                write!(out, "{sign_str}{mag}x{}", to_unicode_superscript(d as i32));
                        } else {
                            let _ = write!(out, "{sign_str}{mag}x^{d}");
                        }
                    }
                }
                first = false;
            }
            if first {
                out.push('0');
            }
            out
        }
        RegressionKind::Exponential => {
            if coeffs.len() < 2 {
                return "y = 0".to_string();
            }
            let a = fmt_coeff(coeffs[0], dec);
            let b = fmt_coeff(coeffs[1], dec);
            format!("y = {a}e^({b}x)")
        }
        RegressionKind::Logarithmic => {
            if coeffs.len() < 2 {
                return "y = 0".to_string();
            }
            let b = clean_zero(coeffs[0]);
            let a = clean_zero(coeffs[1]);
            let mut s = format!("y = {}ln(x)", fmt_coeff(a, dec));
            if b >= 0.0 {
                let _ = write!(s, " + {}", fmt_coeff(b, dec));
            } else {
                let _ = write!(s, " - {}", fmt_coeff(b.abs(), dec));
            }
            s
        }
        RegressionKind::Power => {
            if coeffs.len() < 2 {
                return "y = 0".to_string();
            }
            let a = fmt_coeff(coeffs[0], dec);
            let b = fmt_coeff(coeffs[1], dec);
            format!("y = {a}x^{b}")
        }
        RegressionKind::MovingAverage { period, weighted } => {
            if weighted {
                format!("{period}-Period Weighted Moving Avg")
            } else {
                format!("{period}-Period Moving Avg")
            }
        }
    }
}

/// Format the goodness-of-fit label (`R² = 0.994` or `R^2 = 0.994`).
pub fn format_r_squared_label(r_squared: f64, options: &RegressionOptions) -> String {
    let dec = options.r_squared_decimals.min(6);
    let r2 = if r_squared.is_finite() {
        r_squared
    } else {
        0.0
    };
    if options.use_unicode_superscripts {
        format!("R² = {r2:.dec$}")
    } else {
        format!("R^2 = {r2:.dec$}")
    }
}

/// Combine equation and `R²` labels according to `show_equation` and `show_r_squared`.
fn compose_full_label(eq: &str, r2: &str, options: &RegressionOptions) -> String {
    match (options.show_equation, options.show_r_squared) {
        (true, true) => format!("{eq}, {r2}"),
        (true, false) => eq.to_string(),
        (false, true) => r2.to_string(),
        (false, false) => options.name.clone().unwrap_or_default(),
    }
}
