terraform {
  required_providers {
    aws = { source = "hashicorp/aws", version = ">= 6.74.0" }
  }
}

variable "name" { type = string }
variable "comment" {
  type    = string
  default = null
}
variable "function_arn" { type = string }
variable "endpoint_arn" { type = string }
variable "endpoint_domain" { type = string }
variable "custom_domain" {
  description = "Optional existing ACM certificate and bound Matrix hostname. The certificate must be in us-east-1."
  type        = object({ hostname = string, certificate_arn = string })
  default     = null
  validation {
    condition     = var.custom_domain == null ? true : can(regex("^arn:[a-z-]+:acm:us-east-1:[0-9]{12}:certificate/", var.custom_domain.certificate_arn))
    error_message = "CloudFront requires an ACM certificate from us-east-1."
  }
}

resource "aws_cloudfront_origin_access_control" "matrix" {
  name                              = var.name
  origin_access_control_origin_type = "lambda"
  signing_behavior                  = "always-amz-auth"
  signing_protocol                  = "sigv4"
}

resource "aws_cloudfront_distribution" "matrix" {
  enabled     = true
  comment     = coalesce(var.comment, var.name)
  price_class = "PriceClass_100"
  aliases     = var.custom_domain == null ? [] : [var.custom_domain.hostname]
  origin {
    domain_name              = var.endpoint_domain
    origin_id                = "native"
    origin_access_control_id = aws_cloudfront_origin_access_control.matrix.id
    custom_origin_config {
      http_port              = 80
      https_port             = 443
      origin_protocol_policy = "https-only"
      origin_ssl_protocols   = ["TLSv1.2"]
      origin_read_timeout    = 60
    }
  }
  default_cache_behavior {
    target_origin_id       = "native"
    viewer_protocol_policy = "https-only"
    allowed_methods        = ["GET", "HEAD", "OPTIONS", "PUT", "POST", "PATCH", "DELETE"]
    cached_methods         = ["GET", "HEAD"]
    min_ttl                = 0
    default_ttl            = 0
    max_ttl                = 0
    forwarded_values {
      query_string = true
      headers      = ["Authorization", "Content-Type", "Origin", "Access-Control-Request-Method", "Access-Control-Request-Headers"]
      cookies { forward = "none" }
    }
  }
  restrictions {
    geo_restriction { restriction_type = "none" }
  }
  viewer_certificate {
    cloudfront_default_certificate = var.custom_domain == null
    acm_certificate_arn            = try(var.custom_domain.certificate_arn, null)
    ssl_support_method             = var.custom_domain == null ? null : "sni-only"
    minimum_protocol_version       = var.custom_domain == null ? null : "TLSv1.2_2021"
  }
}

resource "aws_lambdaweb_resource_policy" "matrix" {
  resource_arn = var.function_arn
  policy = jsonencode({ Version = "2012-10-17", Statement = [{
    Sid       = "CloudFrontOnly", Effect = "Allow", Principal = { Service = "cloudfront.amazonaws.com" },
    Action    = "lambda:InvokeWebFunctionEndpoint", Resource = var.endpoint_arn,
    Condition = { StringEquals = { "AWS:SourceArn" = aws_cloudfront_distribution.matrix.arn } }
  }] })
}

output "distribution" {
  value = {
    domain_name    = aws_cloudfront_distribution.matrix.domain_name
    hosted_zone_id = aws_cloudfront_distribution.matrix.hosted_zone_id
  }
  depends_on = [aws_lambdaweb_resource_policy.matrix]
}
