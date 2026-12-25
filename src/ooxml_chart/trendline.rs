//! Analytical solvers for all 6 OOXML DrawingML trendline families and 5 error-bar modes.
//!
//! Trendline solvers:
//! 1. Linear (OLS)
//! 2. Exponential (`y = c * e^(b*x)`)
//! 3. Logarithmic (`y = c * ln(x) + b`)
//! 4. Power (`y = c * x^b`)
//! 5. Polynomial (order 2–6 via Gaussian elimination with partial pivoting)
//! 6. Moving Average (`period >= 2`)

use crate::ooxml_chart::types::{ErrorBarSpec, ErrorBarValType, TrendlineKind, TrendlineSpec};

/// Fitted trendline result with evaluation points, coefficients, $R^2$, and formatted equation.
#[derive(Debug, Clone, PartialEq)]
pub struct FittedTrendline {
    pub kind: TrendlineKind,
    /// Model parameters:
    /// - Linear: `[b, m]` (`y = m*x + b`)
    /// - Exponential: `[c, b]` (`y = c * exp(b*x)`)
    /// - Logarithmic: `[b, c]` (`y = c * ln(x) + b`)
    /// - Power: `[c, b]` (`y = c * x^b`)
    /// - Polynomial(k): `[a_0, a_1, ..., a_k]` (`y = sum a_i * x^i`)
    /// - MovingAvg: empty
    pub coefficients: Vec<f64>,
    pub r_squared: Option<f64>,
    pub equation: String,
    /// Sampled `(x, y)` curve points ready for vector rendering.
    pub eval_points: Vec<(f64, f64)>,
}

impl FittedTrendline {
    /// Evaluate the fitted analytical model at `x` (returns `None` for MovingAvg or invalid domain).
    pub fn eval(&self, x: f64) -> Option<f64> {
        if !x.is_finite() {
            return None;
        }
        let y = match self.kind {
            TrendlineKind::Linear => {
                let b = *self.coefficients.first()?;
                let m = *self.coefficients.get(1)?;
                m * x + b
            }
            TrendlineKind::Exponential => {
                let c = *self.coefficients.first()?;
                let b = *self.coefficients.get(1)?;
                c * (b * x).exp()
            }
            TrendlineKind::Logarithmic => {
                if x <= 0.0 {
                    return None;
                }
                let b = *self.coefficients.first()?;
                let c = *self.coefficients.get(1)?;
                c * x.ln() + b
            }
            TrendlineKind::Power => {
                if x <= 0.0 {
                    return None;
                }
                let c = *self.coefficients.first()?;
                let b = *self.coefficients.get(1)?;
                c * x.powf(b)
            }
            TrendlineKind::Polynomial(_) => {
                let mut acc = 0.0;
                for &coeff in self.coefficients.iter().rev() {
                    acc = acc * x + coeff;
                }
                acc
            }
            TrendlineKind::MovingAvg(_) => return None,
        };
        if y.is_finite() { Some(y) } else { None }
    }

    /// Build the annotation label text honoring `disp_eq` and `disp_r_sqr`.
    pub fn annotation_lines(&self, disp_eq: bool, disp_r_sqr: bool) -> Vec<String> {
        let mut lines = Vec::new();
        if disp_eq && !self.equation.is_empty() {
            lines.push(self.equation.clone());
        }
        if disp_r_sqr && let Some(r2) = self.r_squared {
            lines.push(format!("R² = {r2:.4}"));
        }
        lines
    }
}

/// Fit an OOXML [`TrendlineSpec`] to `(x, y)` data points.
pub fn fit_trendline(spec: &TrendlineSpec, raw_points: &[(f64, f64)]) -> Option<FittedTrendline> {
    let pts: Vec<(f64, f64)> = raw_points
        .iter()
        .copied()
        .filter(|(x, y)| x.is_finite() && y.is_finite())
        .collect();
    if pts.len() < 2 {
        return None;
    }

    let x_min = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let x_max = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    let eval_start = x_min - spec.backward.max(0.0);
    let eval_end = x_max + spec.forward.max(0.0);

    match spec.kind {
        TrendlineKind::Linear => fit_linear(&pts, spec.intercept, eval_start, eval_end),
        TrendlineKind::Exponential => fit_exponential(&pts, spec.intercept, eval_start, eval_end),
        TrendlineKind::Logarithmic => fit_logarithmic(&pts, eval_start, eval_end),
        TrendlineKind::Power => fit_power(&pts, eval_start, eval_end),
        TrendlineKind::Polynomial(order) => fit_polynomial(
            &pts,
            order.clamp(2, 6),
            spec.intercept,
            eval_start,
            eval_end,
        ),
        TrendlineKind::MovingAvg(period) => fit_moving_avg(&pts, period.max(2)),
    }
}

fn fit_linear(
    pts: &[(f64, f64)],
    forced_intercept: Option<f64>,
    eval_start: f64,
    eval_end: f64,
) -> Option<FittedTrendline> {
    let n = pts.len() as f64;
    let (b, m) = if let Some(b0) = forced_intercept {
        let sxx: f64 = pts.iter().map(|(x, _)| x * x).sum();
        if sxx.abs() < 1e-12 {
            return None;
        }
        let sxy: f64 = pts.iter().map(|(x, y)| x * (y - b0)).sum();
        (b0, sxy / sxx)
    } else {
        let sx: f64 = pts.iter().map(|(x, _)| *x).sum();
        let sy: f64 = pts.iter().map(|(_, y)| *y).sum();
        let sxx: f64 = pts.iter().map(|(x, _)| x * x).sum();
        let sxy: f64 = pts.iter().map(|(x, y)| x * y).sum();
        let denom = n * sxx - sx * sx;
        if denom.abs() < 1e-12 {
            return None;
        }
        let m = (n * sxy - sx * sy) / denom;
        let b = (sy - m * sx) / n;
        (b, m)
    };

    let r2 = compute_r_squared(pts, |x| m * x + b);
    let sign = if b >= 0.0 { "+" } else { "-" };
    let equation = format!("y = {:.4}x {sign} {:.4}", m, b.abs());
    let eval_points = vec![
        (eval_start, m * eval_start + b),
        (eval_end, m * eval_end + b),
    ];

    Some(FittedTrendline {
        kind: TrendlineKind::Linear,
        coefficients: vec![b, m],
        r_squared: r2,
        equation,
        eval_points,
    })
}

fn fit_exponential(
    pts: &[(f64, f64)],
    forced_intercept: Option<f64>,
    eval_start: f64,
    eval_end: f64,
) -> Option<FittedTrendline> {
    let pos: Vec<(f64, f64)> = pts.iter().copied().filter(|(_, y)| *y > 0.0).collect();
    if pos.len() < 2 {
        return None;
    }
    let log_pts: Vec<(f64, f64)> = pos.iter().map(|&(x, y)| (x, y.ln())).collect();
    let forced_ln_c = forced_intercept.filter(|&c| c > 0.0).map(f64::ln);
    let lin = fit_linear(&log_pts, forced_ln_c, eval_start, eval_end)?;
    let ln_c = lin.coefficients[0];
    let b = lin.coefficients[1];
    let c = ln_c.exp();
    if !c.is_finite() || !b.is_finite() {
        return None;
    }

    let r2 = compute_r_squared(&pos, |x| c * (b * x).exp());
    let equation = format!("y = {c:.4}e^({b:.4}x)");
    let eval_points = sample_curve(eval_start, eval_end, 48, |x| {
        let y = c * (b * x).exp();
        if y.is_finite() { Some(y) } else { None }
    });

    Some(FittedTrendline {
        kind: TrendlineKind::Exponential,
        coefficients: vec![c, b],
        r_squared: r2,
        equation,
        eval_points,
    })
}

fn fit_logarithmic(pts: &[(f64, f64)], eval_start: f64, eval_end: f64) -> Option<FittedTrendline> {
    let pos: Vec<(f64, f64)> = pts.iter().copied().filter(|(x, _)| *x > 0.0).collect();
    if pos.len() < 2 {
        return None;
    }
    let log_x_pts: Vec<(f64, f64)> = pos.iter().map(|&(x, y)| (x.ln(), y)).collect();
    let lin = fit_linear(&log_x_pts, None, eval_start.max(1e-6), eval_end.max(1e-5))?;
    let b = lin.coefficients[0];
    let c = lin.coefficients[1];

    let r2 = compute_r_squared(&pos, |x| c * x.ln() + b);
    let sign = if b >= 0.0 { "+" } else { "-" };
    let equation = format!("y = {c:.4}ln(x) {sign} {:.4}", b.abs());
    let start = eval_start.max(1e-4);
    let end = eval_end.max(start + 1e-4);
    let eval_points = sample_curve(start, end, 48, |x| {
        if x > 0.0 { Some(c * x.ln() + b) } else { None }
    });

    Some(FittedTrendline {
        kind: TrendlineKind::Logarithmic,
        coefficients: vec![b, c],
        r_squared: r2,
        equation,
        eval_points,
    })
}

fn fit_power(pts: &[(f64, f64)], eval_start: f64, eval_end: f64) -> Option<FittedTrendline> {
    let pos: Vec<(f64, f64)> = pts
        .iter()
        .copied()
        .filter(|(x, y)| *x > 0.0 && *y > 0.0)
        .collect();
    if pos.len() < 2 {
        return None;
    }
    let log_pts: Vec<(f64, f64)> = pos.iter().map(|&(x, y)| (x.ln(), y.ln())).collect();
    let lin = fit_linear(&log_pts, None, eval_start.max(1e-6), eval_end.max(1e-5))?;
    let c = lin.coefficients[0].exp();
    let b = lin.coefficients[1];
    if !c.is_finite() || !b.is_finite() {
        return None;
    }

    let r2 = compute_r_squared(&pos, |x| c * x.powf(b));
    let equation = format!("y = {c:.4}x^{b:.4}");
    let start = eval_start.max(1e-4);
    let end = eval_end.max(start + 1e-4);
    let eval_points = sample_curve(start, end, 48, |x| {
        if x > 0.0 {
            let y = c * x.powf(b);
            if y.is_finite() { Some(y) } else { None }
        } else {
            None
        }
    });

    Some(FittedTrendline {
        kind: TrendlineKind::Power,
        coefficients: vec![c, b],
        r_squared: r2,
        equation,
        eval_points,
    })
}

fn fit_polynomial(
    pts: &[(f64, f64)],
    order: u8,
    forced_intercept: Option<f64>,
    eval_start: f64,
    eval_end: f64,
) -> Option<FittedTrendline> {
    let deg = (order as usize)
        .min(pts.len().saturating_sub(1))
        .clamp(1, 6);

    let coeffs: Vec<f64> = if let Some(a0) = forced_intercept {
        // Fit y - a0 = a1*x + a2*x^2 + ... + a_deg*x^deg
        let m = deg;
        let mut ata = vec![vec![0.0f64; m]; m];
        let mut atb = vec![0.0f64; m];
        for &(x, y) in pts {
            let dy = y - a0;
            let mut pows = vec![0.0f64; m];
            let mut cur = x;
            for p in &mut pows {
                *p = cur;
                cur *= x;
            }
            for i in 0..m {
                atb[i] += pows[i] * dy;
                for j in 0..m {
                    ata[i][j] += pows[i] * pows[j];
                }
            }
        }
        let solved = solve_linear_system(ata, atb)?;
        let mut c = Vec::with_capacity(deg + 1);
        c.push(a0);
        c.extend(solved);
        c
    } else {
        // Shift & scale x to [-1, 1] for numerical stability, then unscale back to monomial basis.
        let x_min = pts.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let x_max = pts.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
        let mid = 0.5 * (x_min + x_max);
        let half = (0.5 * (x_max - x_min)).max(1e-9);

        let m = deg + 1;
        let mut ata = vec![vec![0.0f64; m]; m];
        let mut atb = vec![0.0f64; m];
        for &(x, y) in pts {
            let u = (x - mid) / half;
            let mut pows = vec![1.0f64; m];
            for k in 1..m {
                pows[k] = pows[k - 1] * u;
            }
            for i in 0..m {
                atb[i] += pows[i] * y;
                for j in 0..m {
                    ata[i][j] += pows[i] * pows[j];
                }
            }
        }
        let u_coeffs = solve_linear_system(ata, atb)?;
        // Convert sum_k u_coeffs[k] * ((x - mid)/half)^k into sum_j a_j * x^j via binomial expansion.
        let mut a = vec![0.0f64; m];
        for (k, &ck) in u_coeffs.iter().enumerate() {
            let scale = ck / half.powi(k as i32);
            let mut binom = 1.0f64;
            for (j, slot) in a.iter_mut().enumerate().take(k + 1) {
                let term = scale * binom * (-mid).powi((k - j) as i32);
                *slot += term;
                binom = binom * ((k - j) as f64) / ((j + 1) as f64);
            }
        }
        a
    };

    let eval_poly = |x: f64| -> f64 {
        let mut acc = 0.0;
        for &c in coeffs.iter().rev() {
            acc = acc * x + c;
        }
        acc
    };

    let r2 = compute_r_squared(pts, eval_poly);
    let equation = format_poly_equation(&coeffs);
    let eval_points = sample_curve(eval_start, eval_end, 56, |x| {
        let y = eval_poly(x);
        if y.is_finite() { Some(y) } else { None }
    });

    Some(FittedTrendline {
        kind: TrendlineKind::Polynomial(deg as u8),
        coefficients: coeffs,
        r_squared: r2,
        equation,
        eval_points,
    })
}

fn fit_moving_avg(pts: &[(f64, f64)], period: usize) -> Option<FittedTrendline> {
    let p = period.clamp(2, pts.len());
    let mut eval_points = Vec::new();
    for i in (p - 1)..pts.len() {
        let avg = pts[(i + 1 - p)..=i].iter().map(|(_, y)| *y).sum::<f64>() / (p as f64);
        eval_points.push((pts[i].0, avg));
    }
    if eval_points.is_empty() {
        return None;
    }
    Some(FittedTrendline {
        kind: TrendlineKind::MovingAvg(p),
        coefficients: Vec::new(),
        r_squared: None,
        equation: format!("{p} per. Mov. Avg."),
        eval_points,
    })
}

/// Gaussian elimination with partial pivoting for small dense systems `A * x = b`.
fn solve_linear_system(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    if n == 0 || a.len() != n {
        return None;
    }
    for col in 0..n {
        let mut pivot_row = col;
        let mut max_val = a[col][col].abs();
        for (r, row) in a.iter().enumerate().skip(col + 1) {
            if row[col].abs() > max_val {
                max_val = row[col].abs();
                pivot_row = r;
            }
        }
        if max_val < 1e-14 || !max_val.is_finite() {
            return None;
        }
        if pivot_row != col {
            a.swap(col, pivot_row);
            b.swap(col, pivot_row);
        }
        let pivot = a[col][col];
        for r in (col + 1)..n {
            let factor = a[r][col] / pivot;
            a[r][col] = 0.0;
            #[allow(clippy::needless_range_loop)]
            for c in (col + 1)..n {
                a[r][c] -= factor * a[col][c];
            }
            b[r] -= factor * b[col];
        }
    }

    let mut x = vec![0.0f64; n];
    for r in (0..n).rev() {
        let mut sum = b[r];
        for c in (r + 1)..n {
            sum -= a[r][c] * x[c];
        }
        let val = sum / a[r][r];
        if !val.is_finite() {
            return None;
        }
        x[r] = val;
    }
    Some(x)
}

fn compute_r_squared<F: Fn(f64) -> f64>(pts: &[(f64, f64)], f: F) -> Option<f64> {
    if pts.len() < 2 {
        return None;
    }
    let mean_y = pts.iter().map(|(_, y)| *y).sum::<f64>() / (pts.len() as f64);
    let mut ss_res = 0.0;
    let mut ss_tot = 0.0;
    for &(x, y) in pts {
        let pred = f(x);
        if !pred.is_finite() {
            return None;
        }
        ss_res += (y - pred).powi(2);
        ss_tot += (y - mean_y).powi(2);
    }
    if ss_tot < 1e-12 {
        Some(if ss_res < 1e-12 { 1.0 } else { 0.0 })
    } else {
        Some((1.0 - ss_res / ss_tot).clamp(0.0, 1.0))
    }
}

fn sample_curve<F: Fn(f64) -> Option<f64>>(
    start: f64,
    end: f64,
    steps: usize,
    f: F,
) -> Vec<(f64, f64)> {
    let steps = steps.max(2);
    let mut out = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let t = i as f64 / steps as f64;
        let x = start + (end - start) * t;
        if let Some(y) = f(x) {
            out.push((x, y));
        }
    }
    out
}

fn format_poly_equation(coeffs: &[f64]) -> String {
    let mut parts = Vec::new();
    for (deg, &c) in coeffs.iter().enumerate().rev() {
        let term = match deg {
            0 => format!("{:.4}", c.abs()),
            1 => format!("{:.4}x", c.abs()),
            2 => format!("{:.4}x²", c.abs()),
            3 => format!("{:.4}x³", c.abs()),
            d => format!("{:.4}x^{d}", c.abs()),
        };
        if parts.is_empty() {
            if c < 0.0 {
                parts.push(format!("-{term}"));
            } else {
                parts.push(term);
            }
        } else if c < 0.0 {
            parts.push(format!("- {term}"));
        } else {
            parts.push(format!("+ {term}"));
        }
    }
    format!("y = {}", parts.join(" "))
}

/// Compute `(minus_delta, plus_delta)` per point for an OOXML [`ErrorBarSpec`].
pub fn compute_error_bars(spec: &ErrorBarSpec, values: &[Option<f64>]) -> Vec<Option<(f64, f64)>> {
    let valid: Vec<f64> = values
        .iter()
        .flatten()
        .copied()
        .filter(|v| v.is_finite())
        .collect();

    let (std_dev, std_err) = if valid.len() >= 2 {
        let n = valid.len() as f64;
        let mean = valid.iter().sum::<f64>() / n;
        let var = valid.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0);
        let sd = var.sqrt();
        (sd, sd / n.sqrt())
    } else {
        (0.0, 0.0)
    };

    values
        .iter()
        .enumerate()
        .map(|(idx, opt_v)| {
            let v = (*opt_v)?;
            if !v.is_finite() {
                return None;
            }
            let (minus, plus) = match spec.val_type {
                ErrorBarValType::FixedVal => (spec.val.abs(), spec.val.abs()),
                ErrorBarValType::Percentage => {
                    let d = (v * spec.val / 100.0).abs();
                    (d, d)
                }
                ErrorBarValType::StdDev => {
                    let mult = if spec.val > 0.0 { spec.val } else { 1.0 };
                    let d = (std_dev * mult).abs();
                    (d, d)
                }
                ErrorBarValType::StdErr => (std_err, std_err),
                ErrorBarValType::Custom => {
                    let m = spec.minus.get(idx).copied().unwrap_or(0.0).abs();
                    let p = spec.plus.get(idx).copied().unwrap_or(0.0).abs();
                    (m, p)
                }
            };
            Some((minus, plus))
        })
        .collect()
}
