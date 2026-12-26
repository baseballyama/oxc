//! esrap's precedence table and the rules that read it (esrap 2.4.2, `src/languages/ts/index.js`),
//! for [`crate::CodegenOptions::esrap_precedence`].

use oxc_ast::ast::{
    AssignmentTarget, BinaryExpression, Expression, LogicalExpression, MemberExpression,
    SimpleAssignmentTarget,
};
use oxc_syntax::operator::{BinaryOperator, LogicalOperator};

/// `EXPRESSIONS_PRECEDENCE`: where esrap ranks an expression.
pub fn rank(expression: &Expression<'_>) -> u8 {
    match expression {
        Expression::ParenthesizedExpression(e) => rank(&e.expression),
        Expression::StaticMemberExpression(_)
        | Expression::ComputedMemberExpression(_)
        | Expression::PrivateFieldExpression(_)
        | Expression::ImportMeta(_)
        | Expression::NewTarget(_)
        | Expression::CallExpression(_)
        | Expression::ChainExpression(_)
        | Expression::ImportExpression(_)
        | Expression::NewExpression(_)
        | Expression::TSNonNullExpression(_) => 19,
        Expression::BooleanLiteral(_)
        | Expression::NullLiteral(_)
        | Expression::NumericLiteral(_)
        | Expression::BigIntLiteral(_)
        | Expression::RegExpLiteral(_)
        | Expression::StringLiteral(_)
        | Expression::TSInstantiationExpression(_)
        | Expression::TSTypeAssertion(_) => 18,
        Expression::AwaitExpression(_)
        | Expression::ClassExpression(_)
        | Expression::FunctionExpression(_)
        | Expression::ObjectExpression(_) => 17,
        Expression::UpdateExpression(_) => 16,
        Expression::UnaryExpression(_) => 15,
        Expression::BinaryExpression(_) | Expression::PrivateInExpression(_) => 14,
        Expression::TSAsExpression(_) | Expression::TSSatisfiesExpression(_) => 13,
        Expression::LogicalExpression(_) => 12,
        Expression::ConditionalExpression(_) => 4,
        Expression::ArrowFunctionExpression(_) | Expression::AssignmentExpression(_) => 3,
        Expression::YieldExpression(_) => 2,
        _ => 20,
    }
}

/// `OPERATOR_PRECEDENCE`.
const fn binary_rank(operator: BinaryOperator) -> u8 {
    match operator {
        BinaryOperator::BitwiseOR => 5,
        BinaryOperator::BitwiseXOR => 6,
        BinaryOperator::BitwiseAnd => 7,
        BinaryOperator::Equality
        | BinaryOperator::Inequality
        | BinaryOperator::StrictEquality
        | BinaryOperator::StrictInequality => 8,
        BinaryOperator::LessThan
        | BinaryOperator::GreaterThan
        | BinaryOperator::LessEqualThan
        | BinaryOperator::GreaterEqualThan
        | BinaryOperator::In
        | BinaryOperator::Instanceof => 9,
        BinaryOperator::ShiftLeft
        | BinaryOperator::ShiftRight
        | BinaryOperator::ShiftRightZeroFill => 10,
        BinaryOperator::Addition | BinaryOperator::Subtraction => 11,
        BinaryOperator::Multiplication | BinaryOperator::Remainder | BinaryOperator::Division => 12,
        BinaryOperator::Exponential => 13,
    }
}

const fn logical_rank(operator: LogicalOperator) -> u8 {
    match operator {
        LogicalOperator::Or => 2,
        LogicalOperator::And => 3,
        LogicalOperator::Coalesce => 4,
    }
}

/// The left operand and the operator rank of a binary or logical expression.
enum Operation<'e, 'a> {
    Binary(&'e BinaryExpression<'a>),
    Logical(&'e LogicalExpression<'a>),
}

impl<'e, 'a> Operation<'e, 'a> {
    fn of(expression: &'e Expression<'a>) -> Option<Self> {
        match expression {
            Expression::BinaryExpression(e) => Some(Self::Binary(e)),
            Expression::LogicalExpression(e) => Some(Self::Logical(e)),
            _ => None,
        }
    }

    fn left(&self) -> &'e Expression<'a> {
        match self {
            Self::Binary(e) => &e.left,
            Self::Logical(e) => &e.left,
        }
    }

    const fn rank(&self) -> u8 {
        match self {
            Self::Binary(_) => 14,
            Self::Logical(_) => 12,
        }
    }

    fn operator_rank(&self) -> u8 {
        match self {
            Self::Binary(e) => binary_rank(e.operator),
            Self::Logical(e) => logical_rank(e.operator),
        }
    }

    /// `operand_needs_wrap(node.left, node, false)`.
    fn wraps_left(&self) -> bool {
        let left = self.left().without_parentheses();
        if let (Self::Logical(parent), Expression::LogicalExpression(child)) = (self, left)
            && (parent.operator == LogicalOperator::Coalesce)
                != (child.operator == LogicalOperator::Coalesce)
        {
            return true;
        }
        let power = matches!(self, Self::Binary(e) if e.operator == BinaryOperator::Exponential);
        if power
            && matches!(
                left,
                Expression::UnaryExpression(_)
                    | Expression::AwaitExpression(_)
                    | Expression::TSTypeAssertion(_)
            )
        {
            return true;
        }
        let (child, parent) = (rank(left), self.rank());
        if child != parent {
            return child < parent;
        }
        let Some(left) = Self::of(left) else { return false };
        // Exponentiation is right-associative.
        if power && left.operator_rank() == 13 {
            return true;
        }
        left.operator_rank() < self.operator_rank()
    }
}

/// Whether esrap wraps `operand` as the object of a member expression, a callee or a tag.
pub fn wraps_access_operand(operand: &Expression<'_>) -> bool {
    let operand = operand.without_parentheses();
    matches!(operand, Expression::ChainExpression(_)) || rank(operand) < 19
}

/// `leads_with_curly_or_keyword`: whether a statement that is `expression` starts with `{`,
/// `function` or `class`, so that esrap wraps all of it.
pub fn leads_with_curly_or_keyword(mut expression: &Expression<'_>) -> bool {
    loop {
        expression = expression.without_parentheses();
        if let Some(operation) = Operation::of(expression) {
            if operation.wraps_left() {
                return false;
            }
            expression = operation.left();
            continue;
        }
        expression = match expression {
            Expression::ObjectExpression(_)
            | Expression::FunctionExpression(_)
            | Expression::ClassExpression(_) => return true,
            Expression::AssignmentExpression(e) => match &e.left {
                AssignmentTarget::ObjectAssignmentTarget(_) => return true,
                target => match target.as_member_expression() {
                    Some(member) => match leading_object(member) {
                        Some(object) => object,
                        None => return false,
                    },
                    None => return false,
                },
            },
            Expression::ConditionalExpression(e) => {
                if rank(&e.test) <= 4 {
                    return false;
                }
                &e.test
            }
            Expression::StaticMemberExpression(_)
            | Expression::ComputedMemberExpression(_)
            | Expression::PrivateFieldExpression(_) => {
                match expression.as_member_expression().and_then(leading_object) {
                    Some(object) => object,
                    None => return false,
                }
            }
            Expression::CallExpression(e) => {
                if wraps_access_operand(&e.callee) {
                    return false;
                }
                &e.callee
            }
            Expression::TaggedTemplateExpression(e) => {
                if wraps_access_operand(&e.tag) {
                    return false;
                }
                &e.tag
            }
            Expression::UpdateExpression(e) => {
                if e.prefix {
                    return false;
                }
                match &e.argument {
                    SimpleAssignmentTarget::AssignmentTargetIdentifier(_) => return false,
                    target => match target.as_member_expression().and_then(leading_object) {
                        Some(object) => object,
                        None => return false,
                    },
                }
            }
            Expression::TSAsExpression(e) => &e.expression,
            Expression::TSSatisfiesExpression(e) => &e.expression,
            Expression::TSNonNullExpression(e) => &e.expression,
            _ => return false,
        };
    }
}

/// The object a statement that opens with `member` opens with, unless esrap wraps it.
fn leading_object<'e, 'a>(member: &'e MemberExpression<'a>) -> Option<&'e Expression<'a>> {
    let object = member.object();
    (!wraps_access_operand(object)).then_some(object)
}

/// `arrow_concise_body_needs_wrap`: whether an arrow's expression body starts with `{`, so that
/// esrap wraps all of it.
pub fn arrow_body_needs_wrap(body: &Expression<'_>) -> bool {
    let body = body.without_parentheses();
    if let Some(operation) = Operation::of(body) {
        return !operation.wraps_left() && arrow_body_needs_wrap(operation.left());
    }
    match body {
        Expression::ObjectExpression(_) => true,
        Expression::AssignmentExpression(e) => {
            matches!(e.left, AssignmentTarget::ObjectAssignmentTarget(_))
        }
        Expression::ConditionalExpression(e) => rank(&e.test) > 4 && arrow_body_needs_wrap(&e.test),
        Expression::TSAsExpression(e) => arrow_body_needs_wrap(&e.expression),
        Expression::TSSatisfiesExpression(e) => arrow_body_needs_wrap(&e.expression),
        Expression::TSNonNullExpression(e) => arrow_body_needs_wrap(&e.expression),
        _ => false,
    }
}
