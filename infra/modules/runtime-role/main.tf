terraform {
  required_providers {
    aws = { source = "hashicorp/aws" }
  }
}

variable "role_prefix" { type = string }
variable "function_name" { type = string }
variable "table_arn" { type = string }
variable "media_arn" { type = string }
variable "log_retention_days" {
  type    = number
  default = 7
}

variable "fixture_partitions" {
  description = "Allow writes and transaction checks for historical built-in DM fixtures."
  type        = bool
  default     = true
}

locals {
  fixture_condition_keys = var.fixture_partitions ? ["account"] : []
  fixture_user_keys      = var.fixture_partitions ? ["device-keys#alice", "device-keys#bob", "one-time#alice", "one-time#bob"] : []
  fixture_room_keys      = var.fixture_partitions ? ["room", "room#encrypted"] : []
}

resource "aws_iam_role" "runtime" {
  name_prefix        = var.role_prefix
  assume_role_policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Principal = { Service = "lambda.amazonaws.com" }, Action = "sts:AssumeRole" }] })
}

resource "aws_cloudwatch_log_group" "runtime" {
  name              = "/aws/lambda/web/${var.function_name}"
  retention_in_days = var.log_retention_days
}

resource "aws_iam_role_policy" "runtime" {
  role = aws_iam_role.runtime.id
  policy = jsonencode({ Version = "2012-10-17", Statement = [
    { Effect = "Allow", Action = ["s3:PutObject", "s3:GetObject", "s3:AbortMultipartUpload"], Resource = "${var.media_arn}/matrix-media/*" },
    { Effect = "Allow", Action = ["logs:CreateLogStream", "logs:PutLogEvents"], Resource = "${aws_cloudwatch_log_group.runtime.arn}:*" },
    { Effect = "Allow", Action = ["dynamodb:GetItem", "dynamodb:Query"], Resource = var.table_arn },
    { Effect = "Allow", Action = ["dynamodb:DeleteItem"], Resource = var.table_arn, Condition = { "ForAllValues:StringEquals" = { "dynamodb:LeadingKeys" = ["session"] } } },
    { Effect = "Allow", Action = ["dynamodb:ConditionCheckItem"], Resource = var.table_arn, Condition = { "ForAllValues:StringLike" = { "dynamodb:LeadingKeys" = concat(["roster", "credential"], local.fixture_condition_keys, ["rooms#*", "private#*", "devices#*"]) } } },
    { Effect = "Allow", Action = ["dynamodb:PutItem"], Resource = var.table_arn, Condition = { "ForAllValues:StringEquals" = { "dynamodb:LeadingKeys" = concat(["session"], local.fixture_room_keys, ["txn", "cross-signing"], local.fixture_user_keys) } } },
    { Effect = "Allow", Action = ["dynamodb:UpdateItem"], Resource = var.table_arn, Condition = { "ForAllValues:StringEquals" = { "dynamodb:LeadingKeys" = concat(local.fixture_room_keys, ["device-directory", "credential", "session"]) } } },
    { Effect = "Allow", Action = ["dynamodb:PutItem", "dynamodb:UpdateItem"], Resource = var.table_arn, Condition = { "ForAllValues:StringLike" = { "dynamodb:LeadingKeys" = ["txn", "inbox#*"] } } },
    { Effect = "Allow", Action = ["dynamodb:PutItem", "dynamodb:UpdateItem"], Resource = var.table_arn, Condition = { "ForAllValues:StringLike" = { "dynamodb:LeadingKeys" = ["rooms#*", "private#*", "room-members#*", "device-keys#*", "one-time#*", "account-data#*", "backup#*", "key-signatures#*", "devices#*", "filters#*", "typing#*", "receipts#*", "pushers#*", "push-owners", "push-outbox"] } } }
  ] })
}

output "role_arn" {
  value      = aws_iam_role.runtime.arn
  depends_on = [aws_iam_role_policy.runtime]
}
